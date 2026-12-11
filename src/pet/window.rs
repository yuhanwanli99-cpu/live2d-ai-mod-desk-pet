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

use std::ffi::c_void;
use std::time::{Duration, Instant};

use l2d::asset::ModelPackage;
use l2d::model::LoadedModel;
use l2d::renderer::{FIXED_DT_60HZ, OffscreenRenderer, RgbaFrame};

use super::capture::{self, ChromaMode};
use super::hit;
use super::win32::*;
use super::window_rect;
use crate::config::{DeskPetConfig, HitMode};

/// 动作和口型维持 60 Hz，桌面分层窗口默认每秒提交 30 帧。
fn present_hz(value: Option<&str>) -> u32 {
    if value == Some("60") { 60 } else { 30 }
}

fn wait_for_messages(timeout: Duration) -> Result<(), String> {
    const QS_ALLINPUT: u32 = 0x04ff;
    const MWMO_INPUTAVAILABLE: u32 = 0x0004;
    let millis = timeout.as_micros().div_ceil(1000) as u32;
    let result = unsafe {
        MsgWaitForMultipleObjectsEx(
            0,
            std::ptr::null(),
            millis,
            QS_ALLINPUT,
            MWMO_INPUTAVAILABLE,
        )
    };
    if result == u32::MAX {
        Err(last_os().to_string())
    } else {
        Ok(())
    }
}

fn p95_ms(samples: &mut [Duration]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let index = (samples.len() * 95).div_ceil(100) - 1;
    samples.select_nth_unstable(index).1.as_secs_f64() * 1000.0
}
/// 一轮循环最多补几步：慢机不追帧，但待机速度仍接近真实时间。
const MAX_STEPS_PER_FRAME: u32 = 3;
/// 单轮最多吸收的挂起时间（避免长阻塞后一次补几十步）。
const MAX_CATCH_UP: Duration = Duration::from_millis(100);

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

/// 建窗前把 DPI 感知调到「物理像素」：进程级 Per-Monitor V2 → 线程级 →
/// `SetProcessDPIAware`，都不成就保持系统虚拟化坐标。**不因此报错**。
fn enable_dpi_awareness() -> String {
    // SAFETY: 四个调用都只改本进程/本线程的 DPI 感知标志并读一个 DPI 数值，
    // 不碰内存；返回值是 BOOL / HANDLE。
    let process_ok =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) } != 0;
    let thread_ok = if process_ok {
        false
    } else {
        !unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
            .is_null()
    };
    let system_ok = if process_ok || thread_ok {
        false
    } else {
        (unsafe { SetProcessDPIAware() }) != 0
    };
    let dpi = unsafe { GetDpiForSystem() };
    let percent = if dpi == 0 { 0 } else { dpi as u64 * 100 / 96 };
    if process_ok {
        format!("process=per-monitor-v2 dpi={dpi}({percent}%)")
    } else if thread_ok {
        format!("进程级设置失败，退线程级 per-monitor-v2 dpi={dpi}({percent}%)")
    } else if system_ok {
        format!("退 System DPI aware dpi={dpi}({percent}%)")
    } else {
        format!("设置失败，保持系统虚拟化坐标（可能被放大） dpi={dpi}({percent}%)")
    }
}

/// 窗口过程：退出消息自己处理，其余先给 `hit.rs`（命中/拖动），再交
/// `DefWindowProcW`。本窗没有标题栏/菜单/右键菜单。
unsafe extern "system" fn wnd_proc(
    hwnd: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    match message {
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_REVEAL_PET => {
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
            1
        }
        _ => {
            if let Some(result) = hit::handle(hwnd, message, lparam) {
                return result;
            }
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

/// 一扇宠物窗持有的原生资源；`Drop` 按反序释放。
struct PetWindow {
    hwnd: Hwnd,
    mem_dc: Hdc,
    bitmap: Hbitmap,
    old_bitmap: Handle,
    /// DIB 像素首地址（顶朝下 32bpp BGRA），可用长度 `width*height*4`。
    bits: *mut u8,
    width: i32,
    height: i32,
}

impl PetWindow {
    /// 注册窗口类 → 建窗（`WS_POPUP|WS_VISIBLE` + 调用方给的 ex-style）→ 建 DIB。
    fn create(width: i32, height: i32, origin: Point, ex_style: u32) -> Result<Self, String> {
        let class_name = wide(CLASS_NAME);
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        if instance.is_null() {
            return Err(format!("GetModuleHandleW 失败: {}", last_os()));
        }
        let wnd_class = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: std::ptr::null_mut(),
            h_cursor: std::ptr::null_mut(),
            hbr_background: std::ptr::null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
            h_icon_sm: std::ptr::null_mut(),
        };
        // 进程内重复开窗（mode=pet 关掉再开）：类名已注册
        // ERROR_CLASS_ALREADY_EXISTS=1410 不是错误，复用同一个窗口类。
        let registered = unsafe { RegisterClassExW(&wnd_class) } != 0;
        if !registered {
            let err = last_os();
            if err.raw_os_error() != Some(1410) {
                return Err(format!("RegisterClassExW 失败: {err}"));
            }
        }
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class_name.as_ptr(),
                std::ptr::null(),
                WS_POPUP | WS_VISIBLE,
                origin.x,
                origin.y,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err(format!("CreateWindowExW 失败: {}", last_os()));
        }
        // 屏幕 DC 只用来建内存 DC / DIB，建完立刻还回去（不长期持有）。
        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            unsafe {
                DestroyWindow(hwnd);
            }
            return Err(format!("GetDC(NULL) 失败: {}", last_os()));
        }
        let mem_dc = unsafe { CreateCompatibleDC(screen_dc) };
        if mem_dc.is_null() {
            unsafe {
                ReleaseDC(std::ptr::null_mut(), screen_dc);
                DestroyWindow(hwnd);
            }
            return Err(format!("CreateCompatibleDC 失败: {}", last_os()));
        }
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                bi_size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                bi_width: width,
                // **负高度 = 顶朝下**：第 0 行就是屏幕最上面一行，与 RgbaFrame 行序一致。
                bi_height: -height,
                bi_planes: 1,
                bi_bit_count: 32,
                bi_compression: BI_RGB,
                bi_size_image: (width * height * 4) as u32,
                bi_x_pels_per_meter: 0,
                bi_y_pels_per_meter: 0,
                bi_clr_used: 0,
                bi_clr_important: 0,
            },
            colors: [0],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(
                screen_dc,
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                std::ptr::null_mut(),
                0,
            )
        };
        unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
        if bitmap.is_null() || bits.is_null() {
            let err = last_os();
            unsafe {
                if !bitmap.is_null() {
                    let _ = DeleteObject(bitmap);
                }
                let _ = DeleteDC(mem_dc);
                let _ = DestroyWindow(hwnd);
            }
            return Err(format!("CreateDIBSection 失败: {err}"));
        }
        let old_bitmap = unsafe { SelectObject(mem_dc, bitmap) };
        Ok(Self {
            hwnd,
            mem_dc,
            bitmap,
            old_bitmap,
            bits: bits.cast::<u8>(),
            width,
            height,
        })
    }

    /// 一帧：预乘写进 DIB，再 `UpdateLayeredWindow` 交给 DWM。
    ///
    /// `opacity` 只进 `SourceConstantAlpha`（整窗淡出）；命中测试读的是**原始**
    /// alpha，所以淡出到 0.1 时依然能点中角色。
    fn present(
        &mut self,
        frame: &RgbaFrame,
        opacity: f32,
        chroma: ChromaMode,
    ) -> Result<(), String> {
        if frame.width != self.width as u32 || frame.height != self.height as u32 {
            return Err(format!(
                "帧尺寸 {}x{} 与窗 {}x{} 不一致",
                frame.width, frame.height, self.width, self.height
            ));
        }
        let len = (self.width as usize) * (self.height as usize) * 4;
        // SAFETY: bits 来自 CreateDIBSection，长度 = width*height*4（上面刚校验过帧
        // 尺寸），且这块 DIB 只有本结构这一个写入者。
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits, len) };
        capture::fill_dib(frame, pixels, chroma);
        let size = Size {
            cx: self.width,
            cy: self.height,
        };
        let src = Point { x: 0, y: 0 };
        let blend = capture::blend_function(opacity, chroma);
        // 窗位置以 `hit.rs` 的状态为准（拖动会改它）；只读一次，避免两次加锁。
        let origin = hit::origin();
        let screen_dc = unsafe { GetDC(std::ptr::null_mut()) };
        if screen_dc.is_null() {
            return Err(format!("GetDC(NULL) 失败: {}", last_os()));
        }
        // pptDst = 窗左上角在屏幕上的位置；psize = 源尺寸（与 DIB 同尺寸，不缩放）；
        // pptSrc = 源位图左上角。ULW_ALPHA + AC_SRC_ALPHA ⇒ 按 DIB 的预乘 alpha 混合。
        let ok = unsafe {
            UpdateLayeredWindow(
                self.hwnd,
                screen_dc,
                &origin,
                &size,
                self.mem_dc,
                &src,
                0,
                &blend,
                ULW_ALPHA,
            )
        };
        let err = if ok == 0 { Some(last_os()) } else { None };
        unsafe { ReleaseDC(std::ptr::null_mut(), screen_dc) };
        match err {
            Some(e) => Err(format!("UpdateLayeredWindow 失败: {e}")),
            None => Ok(()),
        }
    }
}

impl Drop for PetWindow {
    fn drop(&mut self) {
        // 反序释放：位图先还出 DC 再删；窗口最后销毁（幂等，已被外部关掉时返回 0）。
        unsafe {
            SelectObject(self.mem_dc, self.old_bitmap);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.mem_dc);
            let _ = DestroyWindow(self.hwnd);
        }
        super::runtime::clear_hwnd();
    }
}

/// 非阻塞抽干消息队列；返回 `false` 表示收到 `WM_QUIT`（该退出了）。
///
/// `PeekMessageW` 的返回值是 BOOL：0 = 队列空，-1 = 出错（不是「有消息」）。
fn pump_messages() -> Result<bool, String> {
    loop {
        let mut msg: Msg = unsafe { std::mem::zeroed() };
        let has = unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) };
        if has == 0 {
            return Ok(true);
        }
        if has < 0 {
            return Err(format!("PeekMessageW 失败: {}", last_os()));
        }
        if msg.message == WM_QUIT {
            return Ok(false);
        }
        unsafe {
            if !super::chat::translate(&mut msg) {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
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
    let chroma = ChromaMode::from_env(); // 仅开窗时读取；默认 transparent。

    // 1) 屏幕几何 → 窗矩形（纯函数在父模块，Linux 单测钉住）。
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if screen_w <= 0 || screen_h <= 0 {
        return Err(format!(
            "拿不到屏幕尺寸（{screen_w}x{screen_h}）：没有可用桌面"
        ));
    }
    let (x, y, width, height) = window_rect(screen_w, screen_h, config.height_ratio);
    tracing::info!(
        target: "desk_pet",
        screen_w,
        screen_h,
        x,
        y,
        width,
        height,
        height_ratio = config.height_ratio,
        hit = config.hit.as_str(),
        opacity = config.opacity,
        always_on_top = config.always_on_top,
        dpi = %dpi_note,
        "宠物窗布局"
    );

    let startup = Instant::now();
    // 2) 离屏渲染器 + 皮套包（沿用「唯一模型根」：cwd / exe 旁的 assets/models/bai）。
    let mut renderer = OffscreenRenderer::new(width as u32, height as u32)
        .map_err(|e| format!("离屏渲染器创建失败: {e}"))?;
    // 当前皮肤；没选过就是出厂 bai。能力不可用 ⇒ 如实失败（不猜路径）。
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
    let mut companion = super::companion::Companion::new(window.hwnd); // 窗开好后才分配事件通道
    hit::refresh_map(&first);
    window.present(&first, super::live::opacity(), chroma)?;
    unsafe {
        ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
    }
    // S6：窗真上屏后才置位（ready 上报依据；线程活着不等于窗开成功）。
    super::runtime::mark_window_opened(x, y, width, height);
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
    loop {
        if !pump_messages()? {
            break;
        }
        let visible = unsafe { IsWindowVisible(window.hwnd) != 0 && IsIconic(window.hwnd) == 0 };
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
        super::skin::apply_pending(&mut renderer);
        accumulated += (now - last_frame).min(MAX_CATCH_UP);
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
        if hit::mode() == HitMode::Window {
            super::raise_alpha_floor_for_window_mode(&mut frame);
        }
        companion.overlay(&mut frame);
        let start = Instant::now();
        hit::refresh_map(&frame);
        hit_map.push(start.elapsed());
        let start = Instant::now();
        window.present(&frame, super::live::opacity(), chroma)?;
        present.push(start.elapsed());
        submit.push(submit_time);
        readback.push(readback_time);
        frame_time.push(now.elapsed());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_rate_limit_and_percentile() {
        assert_eq!(present_hz(None), 30);
        assert_eq!(present_hz(Some("60")), 60);
        assert_eq!(present_hz(Some("120")), 30);
        assert_eq!(p95_ms(&mut []), 0.0);
        let mut samples =
            std::array::from_fn::<_, 100, _>(|i| Duration::from_millis(100 - i as u64));
        assert_eq!(p95_ms(&mut samples), 95.0);
    }
}
