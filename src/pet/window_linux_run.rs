//! Linux 窗线程主体：`window.rs::run_once` 的 Linux 对等实现。
//!
//! # 与 Windows 版的对应
//!
//! 两边的**语义顺序完全一致**，差异只在窗口原语：
//!
//! | 步 | Windows | Linux（本文件） |
//! | --- | --- | --- |
//! | 0 | `SetProcessDpiAwarenessContext` | 无需（X11 用物理像素；缩放由合成器管） |
//! | 1 | `GetSystemMetrics` → `window_rect` | `XDisplayWidth/Height` → 同一 `window_rect` |
//! | 2 | `OffscreenRenderer` + `ModelPackage` | **同一套**（`l2d` 跨平台） |
//! | 3 | 首帧渲染 + coverage 日志 + `>= 0.999` warn | **同一套** |
//! | 4 | `PetWindow::create` + `UpdateLayeredWindow` | `X11Window::create` + `XPutImage` |
//! | 5 | `pump_messages` + 1/60 时间累加器 + 气泡 + 命中表 | **同一骨架** |
//!
//! 第 5 步的三行——气泡进帧 → 命中表 → 上屏——**顺序不能变**，也不能在 Linux 侧
//! 另写一份：那是全平台语义。本文件照抄同一顺序。
//!
//! # 已知降级（真话，写在一处）
//!
//! - **透明**：本步（S-L1）用默认 depth-24 visual，**窗是方的、背景不透明**。
//!   depth-32 ARGB 需要合成器 + `XMatchVisualInfo`，排 S-L2。
//! - **穿透**：`hit` 三档在 S-L1 里**只影响命中判定，不影响窗口输入区域**——
//!   即「点空白处」仍会被本窗吃掉。SHAPE 排 S-L3。
//! - **WSLg**：上面两条都无法改善（RAIL 把窗提成 Windows 顶层矩形窗），
//!   本实现如实按方窗跑。
//!
//! 这三条都会写进 `state_json`（见 `runtime::passthrough_capability`），
//! 让设置页能显示「本机不支持完整透传」，而不是让用户猜。

#![allow(unsafe_code)]

use std::time::{Duration, Instant};

use l2d::asset::ModelPackage;
use l2d::model::LoadedModel;
use l2d::renderer::{FIXED_DT_60HZ, OffscreenRenderer};

use crate::config::{DeskPetConfig, HitMode};

use super::capture::ChromaMode;
use super::window_linux::X11Window;
use super::{MARGIN_MIN_PX, window_rect};

/// 帧节拍（与 Windows 版同一个值：60 Hz）。
const TICK: Duration = Duration::from_millis(16);
/// 单帧最多补几步（落后时丢掉多余累积，不忙等）。
const MAX_STEPS_PER_FRAME: u32 = 4;
/// 单帧最大追赶时长（防止睡眠回来后一次性补上百步）。
const MAX_CATCH_UP: Duration = Duration::from_millis(100);

/// 开窗并跑帧循环（Linux）。窗关闭后返回。
pub fn run_once(config: DeskPetConfig) -> Result<(), String> {
    let chroma = ChromaMode::from_env();

    // 1) 屏幕几何 → 窗矩形（与 Windows 共用同一个纯函数 `window_rect`）。
    let (screen_w, screen_h) = super::window_linux::probe_screen()?;
    if screen_w <= 0 || screen_h <= 0 {
        return Err(format!(
            "拿不到屏幕尺寸（{screen_w}x{screen_h}）：没有可用桌面"
        ));
    }
    let (_x, _y, width, height) = window_rect(screen_w, screen_h, config.height_ratio);

    let wslg = super::window_linux::is_wslg_environment();
    tracing::info!(
        target: "desk_pet",
        screen_w,
        screen_h,
        width,
        height,
        height_ratio = config.height_ratio,
        hit = config.hit.as_str(),
        opacity = config.opacity,
        wslg,
        "宠物窗布局（Linux/X11）"
    );
    if wslg {
        tracing::warn!(
            target: "desk_pet",
            "WSLg（RAIL）下列为方窗：透明与按像素穿透都不可用，见 window_linux.rs 头注"
        );
    }

    // 2) 离屏渲染器 + 皮套包（与 Windows 同一套 `l2d` 调用）。
    let mut renderer = OffscreenRenderer::new(width as u32, height as u32)
        .map_err(|e| format!("离屏渲染器创建失败: {e}"))?;
    let model3 = super::skin::model_path()
        .ok_or_else(|| "模型目录能力不可用（宿主未注入 ModModelCatalog）".to_string())?;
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

    // 3) 首帧先渲染、再开窗（与 Windows 同序：避免「窗先出来、内容还空着」）。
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
            "首帧几乎整帧不透明：说明离屏清屏没透明（Linux 方窗下可接受，但记录在案）"
        );
    }

    // 4) 开窗 → 第一帧上屏。
    // `undecorated` 只在真 Linux 上生效；WSLg 下 `X11Window::create` 会强制 false。
    let window = X11Window::create(width as u32, height as u32, true)?;
    super::live::publish(config);
    if config.hit == HitMode::Window {
        super::raise_alpha_floor_for_window_mode(&mut first);
    }
    window.present(&first, super::live::opacity())?;
    // S6：与 Windows 同一语义——窗真上屏了才置位（进程包 ready 上报依据）。
    if !super::runtime::mark_window_opened(_x, _y, width, height) {
        return Ok(());
    }
    tracing::info!(
        target: "desk_pet",
        wslg,
        "宠物窗已创建（Linux/X11）"
    );

    // 5) 帧循环：与 Windows 同一骨架（抽事件 → 时间累加 → 渲染 → 气泡 → 命中 → 上屏）。
    let mut next_tick = Instant::now() + TICK;
    let mut last = Instant::now();
    let mut accumulated = Duration::ZERO;
    let step = Duration::from_secs_f32(FIXED_DT_60HZ);
    let mut frames: u64 = 0;
    let mut render_time = Duration::ZERO;
    loop {
        if super::runtime::is_closing() || !window.pump()? {
            break; // DestroyNotify：窗已销毁
        }
        let _ = super::skin::apply_pending(&mut renderer, |candidate| {
            if config.hit == HitMode::Window {
                super::raise_alpha_floor_for_window_mode(candidate);
            }
            window.present(candidate, super::live::opacity())
        });
        let now = Instant::now();
        accumulated += (now - last).min(MAX_CATCH_UP);
        last = now;
        let mut steps = 0;
        while accumulated >= step && steps < MAX_STEPS_PER_FRAME {
            super::bridge::update_renderer(&mut renderer)
                .map_err(|e| format!("update 失败: {e}"))?;
            accumulated -= step;
            steps += 1;
        }
        if steps > 0 {
            let started = Instant::now();
            let mut frame = renderer
                .render_frame()
                .map_err(|e| format!("渲染失败: {e}"))?;
            if config.hit == HitMode::Window {
                super::raise_alpha_floor_for_window_mode(&mut frame);
            }
            candidate_lifecycle_hooks(&mut frame);
            window.present(&frame, super::live::opacity())?;
            render_time += started.elapsed();
            frames += 1;
        }
        let now = Instant::now();
        if next_tick > now {
            std::thread::sleep(next_tick - now);
            next_tick += TICK;
        } else {
            next_tick = now + TICK;
        }
    }

    if frames > 0 {
        let avg_ms = render_time.as_secs_f64() * 1000.0 / frames as f64;
        tracing::info!(
            target: "desk_pet",
            frames,
            avg_ms,
            "宠物窗渲染统计（Linux）"
        );
    }
    let _ = chroma; // 绿幕只影响 DIB 合成，X11 侧 S-L2 才接
    Ok(())
}

/// 气泡编排钩子（S-L4 接入；现在只占位，保持与 Windows 帧循环同序）。
///
/// Windows 版这里调用 `companion.tick(&mut frame)`（气泡画进同一帧）与
/// `hit::refresh_map(&frame)`（命中表读最近一帧）。Linux 侧在 S-L4 前没有
/// 文字栅格，故暂为空——但**调用点留在这里**，避免接线时再改一次帧循环。
fn candidate_lifecycle_hooks(_frame: &mut l2d::renderer::RgbaFrame) {}

/// `window_rect` 里 `MARGIN_MIN_PX` 的再导出（供单测对比两平台同值）。
pub const fn margin_floor() -> i32 {
    MARGIN_MIN_PX
}
