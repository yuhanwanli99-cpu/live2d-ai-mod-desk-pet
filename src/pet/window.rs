//! 宠物窗本体：Win32 分层窗 + 离屏皮套 + 命中/拖动 + DPI。
//! 只在 **Windows 目标**编译（父模块 `#[cfg(windows)] mod window;`）；非 Windows
//! 不编译本文件，也不链接 user32/gdi32。裸绑定全在 `win32.rs`（本文件只写策略），
//! 命中判定与拖动状态在 `hit.rs`。
//! # 画法
//! - 皮套由进程内 `OffscreenRenderer` 渲染（直通 alpha 的 `RgbaFrame`），经父模块
//!   `fill_premultiplied_bgra` 预乘后写进 32bpp 顶朝下 DIB，再 `UpdateLayeredWindow`
//!   （`ULW_ALPHA` + `AC_SRC_ALPHA`）交 DWM；`opacity` 走 `SourceConstantAlpha`；
//! - **不进 WebView、不碰 /render、不改 wasm 背景/口型**：WebGPU surface 只能 Opaque
//!   合成（`l2d-wasm-demo/.../surface/background.rs`），「让 canvas 透明」走不通；
//! - 离屏清屏本来就是 `Clear(TRANSPARENT)`，读回 `unpremultiply` 成直通 alpha ⇒
//!   **l2d 一行未改**；真机首帧 `coverage = 0.0825`（皮套以外确实全透明）。
//! # 命中与拖动
//! `hit = opaque`（缺省）时窗口**不挂**常驻 `WS_EX_TRANSPARENT`：`WM_NCHITTEST`
//! 转给 `hit.rs` 按最近一帧 alpha 回答 `HTCLIENT` / `HTTRANSPARENT`。左键按下即拖动
//! （`SetCapture` + `SetWindowPos`），松手留下新位置（建窗时才用 `window_rect`）。
//! `through` 恢复整窗穿透；`window` 整矩形吃鼠标（调试，帧 alpha 抬到 1 才生效）。
//! # 失败语义
//! 任何一步失败都返回 `Err(String)`；调用方（`start_if_armed` 的线程体）只记
//! `tracing::error!`，**HTTP 服务继续、进程退出码不变**。窗口被外部关掉
//! （`WM_DESTROY`）时线程正常结束。
//! 真机证据：`D:\live2dai\plan\VERIFY-desk-pet-win.md`（H1 / H3 / H4）。
#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use l2d::asset::ModelPackage;
use l2d::model::LoadedModel;
use l2d::renderer::{FIXED_DT_60HZ, OffscreenRenderer, RgbaFrame};

use super::capture::{self, ChromaMode};
use super::hit;
use super::win32::*;
use super::window_rect;
use crate::config::{DeskPetConfig, HitMode};

pub(super) mod bubble_popup;
pub(super) mod geometry;
mod loop_driver;
mod surface;

use geometry::enable_dpi_awareness;
use loop_driver::{
    MAX_CATCH_UP, MAX_STEPS_PER_FRAME, p95_ms, present_hz, pump_messages, wait_for_messages,
};
use surface::{Dib, PetWindow};

/// 扩展样式：分层 + 不进 Alt+Tab + 不抢焦点；置顶与整窗穿透按配置加。
/// `hit = opaque` / `window` **不带** `WS_EX_TRANSPARENT`：那一位是 0.4.3 的整窗
/// 穿透开关，带上就再也收不到 `WM_NCHITTEST` 与鼠标消息了。
fn ex_style_for(pet_config: &DeskPetConfig) -> u32 {
    let mut style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
    if pet_config.always_on_top {
        style |= WS_EX_TOPMOST;
    }
    if pet_config.hit == HitMode::Through {
        style |= WS_EX_TRANSPARENT;
    }
    style
}

/// 窗口过程：退出消息自己处理，其余先给 `hit.rs`（命中/拖动），再交
/// `DefWindowProcW`。本窗没有标题栏/菜单/右键菜单。
unsafe extern "system" fn wnd_proc(
    hwnd: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    if super::tray_win::handle(hwnd, message, wparam, lparam) {
        return 0;
    }
    match message {
        WM_DESTROY => {
            super::runtime::begin_close();
            0
        }
        WM_CLOSE => {
            if wparam == 0 || wparam == super::runtime::generation() {
                super::runtime::begin_close();
            }
            0
        }
        WM_DPICHANGED if lparam != 0 => {
            let suggested = unsafe { *(lparam as *const Rect) };
            geometry::request(geometry::Request::Dpi {
                dpi: (wparam & 0xffff) as u32,
                suggested,
            });
            0
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE => {
            geometry::request(geometry::Request::Layout);
            0
        }
        WM_MOUSEWHEEL if wparam & 8 != 0 => {
            geometry::request(geometry::Request::Wheel {
                steps: f64::from((wparam >> 16) as i16) / 120.,
                pointer: Point {
                    x: i32::from(lparam as i16),
                    y: i32::from((lparam >> 16) as i16),
                },
            });
            0
        }
        WM_REVEAL_PET
            if (wparam == 0 || wparam == super::runtime::generation())
                && !super::runtime::is_closing() =>
        {
            if hit::mode() == HitMode::Through {
                hit::set_mode(hwnd, HitMode::Opaque);
            }
            unsafe {
                ShowWindow(
                    hwnd,
                    if IsIconic(hwnd) != 0 {
                        SW_RESTORE
                    } else {
                        SW_SHOWNOACTIVATE
                    },
                );
            }
            let visible = unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 };
            super::runtime::set_visible(visible);
            isize::from(visible)
        }
        WM_REVEAL_PET => 0,
        _ => {
            if let Some(result) = hit::handle(hwnd, message, lparam) {
                return result;
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

/// 开窗、跑帧循环，直到窗口被关闭或出错。
///
/// 返回 `Ok(())` = 窗口被关掉（线程正常结束）；`Err` = 没开起来或中途
/// 失败（调用方只记 error，HTTP 服务继续）。
pub fn run_once(config: DeskPetConfig) -> Result<(), String> {
    // 0) DPI 感知：必须赶在建任何窗之前（坐标、`WM_NCHITTEST`、窗口尺寸全是物理像素）。
    let dpi_note = enable_dpi_awareness();
    geometry::take();
    let chroma = ChromaMode::from_env(); // 仅开窗时读取；默认 transparent。

    let (origin, width, height, mut logical_height, mut dpi) =
        geometry::restore(super::state::placement().as_ref(), config.height_ratio)?;
    let Point { x, y } = origin;
    tracing::info!(target: "desk_pet", x, y, width, height, dpi = %dpi_note, "宠物窗布局");

    let startup = Instant::now();
    // 2) 离屏渲染器 + 皮套包（沿用「唯一模型根」：cwd / exe 旁的 assets/models/bai）。
    let mut renderer = OffscreenRenderer::new(width as u32, height as u32)
        .map_err(|e| format!("离屏渲染器创建失败: {e}"))?;
    // 当前皮肤；没选过就是出厂 bai。能力不可用 ⇒ 如实失败（不猜路径）。
    let model3 = super::skin::model_path()
        .ok_or_else(|| "模型目录能力不可用（宿主未注入 ModModelCatalog）".to_string())?;
    super::expression::reset(&model3);
    let package = ModelPackage::load(&model3)
        .map_err(|e| format!("加载皮套包失败（{}）: {e}", model3.display()))?;
    let loaded = LoadedModel::resolve(package).map_err(|e| format!("解析皮套失败: {e}"))?;
    renderer
        .load_model(&loaded)
        .map_err(|e| format!("装载皮套失败: {e}"))?;
    tracing::info!(
        target: "desk_pet",
        model = %model3.display(),
        adapter = renderer.gpu_adapter(),
        "宠物窗离屏渲染器就绪"
    );

    // 3) 首帧先渲染、再开窗：避免「窗先出来、内容还空着」的那一小段。
    super::bridge::update_renderer(&mut renderer).map_err(|e| format!("首帧 update 失败: {e}"))?;
    let mut first = renderer
        .render_frame()
        .map_err(|e| format!("首帧渲染失败: {e}"))?;
    let coverage = first.alpha_coverage();
    tracing::info!(
        target: "desk_pet",
        adapter = renderer.gpu_adapter(),
        width = first.width,
        height = first.height,
        coverage,
        bbox = ?first.visible_bbox(),
        "首帧读回（直通 alpha）"
    );
    if coverage >= 0.999 {
        tracing::warn!(
            target: "desk_pet",
            coverage,
            "首帧几乎整帧不透明：分层窗会显示一整块矩形。离屏清屏本来就是 Clear(TRANSPARENT)，先按未验记录"
        );
    }

    // 4) 开窗 → 装命中态 → 第一帧上屏 → 显示（不抢焦点）。
    let ex_style = ex_style_for(&config);
    let mut window = PetWindow::create(width, height, Point { x, y }, ex_style)?;
    super::runtime::set_hwnd(window.hwnd);
    super::chat::set_pet_hwnd(window.hwnd);
    if config.hit == HitMode::Window {
        // 分层窗 alpha=0 的像素系统级穿透：抬到 1 才能「整矩形吃鼠标」（调试）。
        super::raise_alpha_floor_for_window_mode(&mut first);
    }
    super::live::publish(config);
    hit::install(config, Point { x, y });
    let _hotkey =
        super::state::wake_hotkey().then(|| super::tray_win::WakeHotkey::register(window.hwnd));
    let _tray = super::state::tray_enabled().then(|| super::tray_win::Tray::new(window.hwnd));
    let mut companion = super::companion::Companion::new(window.hwnd); // 窗开好后才分配事件通道
    hit::refresh_map(&first);
    window.present(&first, super::live::opacity(), chroma)?;
    // S6：窗真上屏后才置位（ready 上报依据；线程活着不等于窗开成功）。
    if !super::runtime::mark_window_opened(x, y, width, height) {
        return Ok(());
    }
    unsafe { ShowWindow(window.hwnd, SW_SHOWNOACTIVATE) };
    tracing::info!(
        target: "desk_pet",
        ex_style,
        first_frame_ms = startup.elapsed().as_millis() as u64,
        "宠物窗已创建（无边框 / 置顶按配置 / 命中按 alpha / 不进 Alt+Tab）"
    );

    let fps_limit = present_hz(std::env::var("LIVE2D_AI_DESK_PET_FPS").ok().as_deref());
    let interval = Duration::from_secs_f64(1.0 / f64::from(fps_limit));
    let step = Duration::from_secs_f32(FIXED_DT_60HZ);
    let mut last_frame = Instant::now();
    let mut next_frame = last_frame + interval;
    let mut accumulated = Duration::ZERO;
    let mut sample_started = last_frame;
    let mut submit = Vec::new();
    let mut readback = Vec::new();
    let mut hit_map = Vec::new();
    let mut present = Vec::new();
    let mut frame_time = Vec::new();
    let mut frame = first;
    let mut was_visible = true;
    let mut gaze = super::interaction::Gaze::default();
    let mut tap = None;
    let mut active_path = model3;
    let mut model_watch = super::model_watch::Watch::new(&active_path);
    let mut save_after = None;
    let mut saved_origin = (x, y);
    loop {
        if super::runtime::is_closing() || !pump_messages()? || super::runtime::is_closing() {
            break;
        }
        let visible = unsafe { IsWindowVisible(window.hwnd) != 0 && IsIconic(window.hwnd) == 0 };
        if visible != was_visible {
            super::runtime::set_visible(visible);
        }
        let now = Instant::now();
        companion.tick(now);
        let elapsed = now.duration_since(sample_started);
        if visible != was_visible || elapsed >= Duration::from_secs(5) {
            if elapsed >= Duration::from_millis(250) {
                tracing::info!(
                    target: "desk_pet",
                    visible = was_visible,
                    fps_limit,
                    fps = frame_time.len() as f64 / elapsed.as_secs_f64(),
                    frames = frame_time.len(),
                    sample_s = elapsed.as_secs_f64(),
                    submit_p95_ms = p95_ms(&mut submit),
                    readback_p95_ms = p95_ms(&mut readback),
                    hit_p95_ms = p95_ms(&mut hit_map),
                    present_p95_ms = p95_ms(&mut present),
                    frame_p95_ms = p95_ms(&mut frame_time),
                    "宠物窗提交帧率"
                );
            }
            sample_started = now;
            submit.clear();
            readback.clear();
            hit_map.clear();
            present.clear();
            frame_time.clear();
        }
        if !visible {
            companion.hide_bubbles();
            was_visible = false;
            accumulated = Duration::ZERO;
            wait_for_messages(Duration::from_millis(100))?;
            continue;
        }
        if !was_visible {
            was_visible = true;
            accumulated = step;
            last_frame = now;
            next_frame = now;
        }
        if now < next_frame {
            wait_for_messages(next_frame - now)?;
            continue;
        }

        next_frame = (next_frame + interval).max(now);
        for request in geometry::take() {
            let (old_w, old_h) = (window.dib().width, window.dib().height);
            let Some((origin, new_w, new_h, logical, new_dpi, save)) =
                geometry::target(request, hit::origin(), old_w, old_h, logical_height, dpi)
            else {
                continue;
            };
            if let Err(error) = resize(&mut window, &mut renderer, origin, new_w, new_h, chroma) {
                tracing::warn!(target: "desk_pet", "保留当前尺寸，缩放未生效：{error}");
                continue;
            }
            logical_height = logical;
            dpi = new_dpi;
            if save {
                save_after = Some(now + Duration::from_millis(400));
            }
        }
        let origin = hit::origin();
        if !hit::is_dragging() && saved_origin != (origin.x, origin.y) {
            saved_origin = (origin.x, origin.y);
            save_after = Some(now + Duration::from_millis(400));
        }
        if save_after.is_some_and(|deadline| now >= deadline) && !hit::is_dragging() {
            save_after = None;
            let (width, height) = (window.dib().width, window.dib().height);
            if let Some(placement) = geometry::snapshot(origin, width, height, logical_height) {
                super::state::set_placement(placement);
            }
        }

        if model_watch.as_mut().is_some_and(|watch| watch.ready(now)) {
            super::skin::reload(&active_path);
        }
        if let Some(path) = super::skin::apply_pending(&mut renderer, |candidate| {
            if hit::mode() == HitMode::Window {
                super::raise_alpha_floor_for_window_mode(candidate);
            }
            window.present(candidate, super::live::opacity(), chroma)?;
            hit::refresh_map(candidate);
            Ok(())
        }) {
            super::expression::reset(&path);
            if active_path != path {
                active_path = path;
                model_watch = super::model_watch::Watch::new(&active_path);
            }
        }
        super::expression::apply(renderer.core(), super::bridge::is_playing());
        let elapsed = (now - last_frame).min(MAX_CATCH_UP);
        accumulated += elapsed;
        tap = hit::take_tap().or(tap);
        apply_pointer_pose(window.hwnd, renderer.core(), &mut gaze, tap, now, elapsed);
        last_frame = now;
        let mut steps = 0;
        while accumulated >= step && steps < MAX_STEPS_PER_FRAME {
            super::bridge::update_renderer(&mut renderer)
                .map_err(|e| format!("update 失败: {e}"))?;
            accumulated -= step;
            steps += 1;
        }
        if steps == MAX_STEPS_PER_FRAME {
            accumulated = accumulated.min(step);
        }
        let (submit_time, readback_time) = renderer
            .render_into_profiled(&mut frame)
            .map_err(|e| format!("渲染失败: {e}"))?;
        let start = Instant::now();
        hit::refresh_map(&frame);
        hit_map.push(start.elapsed());
        if hit::mode() == HitMode::Window {
            super::raise_alpha_floor_for_window_mode(&mut frame);
        }
        companion.overlay(&mut frame);
        let start = Instant::now();
        window.present(&frame, super::live::opacity(), chroma)?;
        present.push(start.elapsed());
        submit.push(submit_time);
        readback.push(readback_time);
        frame_time.push(now.elapsed());
    }
    Ok(())
}
fn resize(
    window: &mut PetWindow,
    renderer: &mut OffscreenRenderer,
    origin: Point,
    width: i32,
    height: i32,
    chroma: ChromaMode,
) -> Result<(), String> {
    let (old_width, old_height) = renderer.size();
    if (old_width, old_height) == (width as u32, height as u32) {
        hit::set_origin(origin);
        super::runtime::update_rect(origin.x, origin.y, width, height);
        return Ok(());
    }
    let mut dib = Dib::new(width, height)?;
    renderer
        .resize(width as u32, height as u32)
        .map_err(|err| err.to_string())?;
    let first = renderer
        .render_frame()
        .map_err(|err| err.to_string())
        .and_then(|mut first| {
            if hit::mode() == HitMode::Window {
                super::raise_alpha_floor_for_window_mode(&mut first);
            }
            dib.present(window.hwnd, origin, &first, super::live::opacity(), chroma)?;
            Ok(first)
        });
    match first {
        Ok(first) => {
            window.replace_dib(dib);
            hit::set_origin(origin);
            hit::refresh_map(&first);
            super::runtime::update_rect(origin.x, origin.y, width, height);
            Ok(())
        }
        Err(error) => {
            renderer
                .resize(old_width, old_height)
                .map_err(|err| err.to_string())?;
            Err(error)
        }
    }
}

fn apply_pointer_pose(
    hwnd: Hwnd,
    model: &mut l2d::renderer::ModelRendererCore,
    gaze: &mut super::interaction::Gaze,
    tap: Option<Instant>,
    now: Instant,
    elapsed: Duration,
) {
    const EYE_X: &str = "ParamEyeBallX";
    const EYE_Y: &str = "ParamEyeBallY";
    const NOD: &str = "ParamAngleY";
    let speaking = super::bridge::is_playing();
    let mut rect = Rect::default();
    let mut pointer = Point::default();
    let enabled = super::menu_state::get().gaze;
    let target = if enabled
        && !speaking
        && unsafe { GetWindowRect(hwnd, &mut rect) != 0 && GetCursorPos(&mut pointer) != 0 }
    {
        let w = (rect.right - rect.left).max(1) as f32;
        let h = (rect.bottom - rect.top).max(1) as f32;
        let x = (pointer.x - rect.left) as f32 / w - 0.5;
        let y = (pointer.y - rect.top) as f32 / h - 0.35;
        (x.abs() <= 1. && y.abs() <= 1.).then_some([x, -y])
    } else {
        None
    };
    let [x, y] = gaze.step(target, elapsed);
    if enabled && !speaking && (target.is_some() || x.abs().max(y.abs()) > 0.004) {
        model.set_parameter(EYE_X, x);
        model.set_parameter(EYE_Y, y);
    } else {
        model.clear_parameter(EYE_X);
        model.clear_parameter(EYE_Y);
    }
    let tap_phase = tap.map(|t| now.saturating_duration_since(t).as_secs_f32() / 0.32);
    if !speaking && let Some(phase) = tap_phase.filter(|&phase| phase < 1.) {
        model.set_parameter(NOD, -7. * (phase * std::f32::consts::PI).sin());
    } else {
        model.clear_parameter(NOD);
    }
}
