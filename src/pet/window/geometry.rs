//! 窗口工作区和 DPI。
use super::*;

/// 建窗前把 DPI 感知调到「物理像素」：进程级 Per-Monitor V2 → 线程级 →
/// `SetProcessDPIAware`，都不成就保持系统虚拟化坐标。**不因此报错**。
pub(super) fn enable_dpi_awareness() -> String {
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

#[repr(C)]
struct MonitorName {
    info: MonitorInfo,
    device: [u16; 32],
}

pub(in crate::pet) fn monitor_work(window: Hwnd) -> Option<Rect> {
    monitor_info(unsafe { MonitorFromWindow(window, MONITOR_DEFAULTTONEAREST) })
        .map(|(work, _)| work)
}

fn monitor_info(monitor: Handle) -> Option<(Rect, String)> {
    let mut extended: MonitorName = unsafe { std::mem::zeroed() };
    extended.info.cb_size = std::mem::size_of::<MonitorName>() as u32;
    if unsafe { GetMonitorInfoW(monitor, &mut extended.info) } == 0 {
        return None;
    }
    let len = extended
        .device
        .iter()
        .position(|&ch| ch == 0)
        .unwrap_or(extended.device.len());
    Some((
        extended.info.work,
        String::from_utf16_lossy(&extended.device[..len]),
    ))
}

fn dpi_for(monitor: Handle) -> u32 {
    let mut x = 0;
    let mut y = 0;
    if unsafe { GetDpiForMonitor(monitor, 0, &mut x, &mut y) } == 0 {
        return x.max(96);
    }
    unsafe { GetDpiForSystem() }.max(96)
}

#[derive(Clone, Debug, serde::Deserialize, serde::Serialize)]
pub(in crate::pet) struct Placement {
    device: String,
    x_ratio: f64,
    y_ratio: f64,
    logical_height: f64,
    last_rect: [i32; 4],
}

fn named_monitor(device: &str) -> Handle {
    struct Search<'a> {
        device: &'a str,
        found: Handle,
    }
    unsafe extern "system" fn each(monitor: Handle, _: Hdc, _: *const Rect, data: Lparam) -> Bool {
        let search = unsafe { &mut *(data as *mut Search) };
        if monitor_info(monitor).is_some_and(|(_, name)| name == search.device) {
            search.found = monitor;
            return 0;
        }
        1
    }
    let mut search = Search {
        device,
        found: std::ptr::null_mut(),
    };
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            each,
            (&mut search as *mut Search) as Lparam,
        )
    };
    search.found
}

fn rect_at(origin: Point, width: i32, height: i32) -> Rect {
    Rect {
        left: origin.x,
        top: origin.y,
        right: origin.x.saturating_add(width),
        bottom: origin.y.saturating_add(height),
    }
}

fn work_extent(work: Rect) -> (i32, i32) {
    (
        (work.right - work.left).max(1),
        (work.bottom - work.top).max(1),
    )
}

fn size_at(work: Rect, logical: f64, dpi: u32) -> (i32, i32) {
    let (available_w, available_h) = work_extent(work);
    let max = available_h
        .min(available_w.saturating_mul(3) / 2)
        .clamp(1, 2048);
    let height =
        ((logical.clamp(96., 2048.) * f64::from(dpi) / 96.).round() as i32).clamp(96.min(max), max);
    ((height.saturating_mul(2) / 3).max(1), height)
}

fn clamped(origin: Point, work: Rect, width: i32, height: i32) -> Point {
    Point {
        x: origin
            .x
            .clamp(work.left, (work.right - width).max(work.left)),
        y: origin
            .y
            .clamp(work.top, (work.bottom - height).max(work.top)),
    }
}

pub(super) fn restore(
    placement: Option<&Placement>,
    ratio: f32,
) -> Result<(Point, i32, i32, f64, u32), String> {
    let previous = placement
        .map(|p| Rect {
            left: p.last_rect[0],
            top: p.last_rect[1],
            right: p.last_rect[2],
            bottom: p.last_rect[3],
        })
        .unwrap_or_default();
    // MonitorFromRect 自动按最大交叠选择。完全脱离时返回主屏。
    let fallback = unsafe { MonitorFromRect(&previous, 1) };
    let preferred = placement
        .map(|p| named_monitor(&p.device))
        .unwrap_or_default();
    let monitor = if preferred.is_null() {
        fallback
    } else {
        preferred
    };
    let (work, _) = monitor_info(monitor).ok_or_else(|| "没有可用的显示器工作区".to_string())?;
    let dpi = dpi_for(monitor);
    let (work_w, work_h) = work_extent(work);
    if let Some(p) = placement
        .filter(|p| p.logical_height.is_finite() && p.x_ratio.is_finite() && p.y_ratio.is_finite())
    {
        let (width, height) = size_at(work, p.logical_height, dpi);
        let origin = Point {
            x: work.left
                + (p.x_ratio.clamp(0., 1.) * f64::from((work_w - width).max(0))).round() as i32,
            y: work.top
                + (p.y_ratio.clamp(0., 1.) * f64::from((work_h - height).max(0))).round() as i32,
        };
        return Ok((origin, width, height, p.logical_height, dpi));
    }
    let (x, y, width, height) = window_rect(work_w, work_h, ratio);
    Ok((
        Point {
            x: x + work.left,
            y: y + work.top,
        },
        width,
        height,
        f64::from(height) * 96. / f64::from(dpi),
        dpi,
    ))
}

pub(super) fn snapshot(
    origin: Point,
    width: i32,
    height: i32,
    logical_height: f64,
) -> Option<Placement> {
    let rect = rect_at(origin, width, height);
    let monitor = unsafe { MonitorFromRect(&rect, 1) };
    let (work, device) = monitor_info(monitor)?;
    let (work_w, work_h) = work_extent(work);
    Some(Placement {
        device,
        logical_height,
        x_ratio: f64::from(origin.x - work.left) / f64::from((work_w - width).max(1)),
        y_ratio: f64::from(origin.y - work.top) / f64::from((work_h - height).max(1)),
        last_rect: [rect.left, rect.top, rect.right, rect.bottom],
    })
}

pub(in crate::pet) enum Request {
    Layout,
    Recenter,
    Preset(u8),
    Dpi { dpi: u32, suggested: Rect },
    Wheel { steps: f64, pointer: Point },
}

thread_local! {
    static REQUESTS: std::cell::RefCell<Vec<Request>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub(in crate::pet) fn request(message: Request) {
    REQUESTS.with(|queue| {
        let mut queue = queue.borrow_mut();
        if queue.len() == 32 {
            queue.remove(0);
        }
        queue.push(message);
    });
}

pub(super) fn take() -> Vec<Request> {
    REQUESTS.with(|queue| std::mem::take(&mut *queue.borrow_mut()))
}

pub(super) fn target(
    request: Request,
    origin: Point,
    width: i32,
    height: i32,
    logical: f64,
    dpi: u32,
) -> Option<(Point, i32, i32, f64, u32, bool)> {
    let current = rect_at(origin, width, height);
    let (reference, next_dpi, next_logical, pointer, save) = match request {
        Request::Layout => (current, None, logical, None, false),
        Request::Recenter => (current, None, logical, None, true),
        Request::Preset(_) => (current, Some(dpi), logical, None, true),
        Request::Dpi { dpi, suggested } => (suggested, Some(dpi), logical, None, false),
        Request::Wheel { steps, pointer } => (
            current,
            Some(dpi),
            (logical * 1.1_f64.powf(steps)).clamp(96., 1536.),
            Some(pointer),
            true,
        ),
    };
    let monitor = unsafe { MonitorFromRect(&reference, 1) };
    let (work, _) = monitor_info(monitor)?;
    let next_dpi = next_dpi.unwrap_or_else(|| dpi_for(monitor)).max(96);
    let next_logical = if let Request::Preset(percent) = request {
        let factor = if percent == 0 {
            1.
        } else {
            f64::from(percent) / 100.
        };
        f64::from(work_extent(work).1) * f64::from(crate::config::HEIGHT_RATIO_DEFAULT) * 96.
            / f64::from(next_dpi)
            * factor
    } else {
        next_logical
    };
    let (new_w, new_h) = size_at(work, next_logical, next_dpi);
    let new_origin = match pointer {
        None if matches!(request, Request::Recenter) => Point {
            x: work.left + (work_extent(work).0 - new_w) / 2,
            y: work.top + (work_extent(work).1 - new_h) / 2,
        },
        Some(pointer) => Point {
            x: pointer.x
                - (f64::from(pointer.x - origin.x) / f64::from(width) * f64::from(new_w)).round()
                    as i32,
            y: pointer.y
                - (f64::from(pointer.y - origin.y) / f64::from(height) * f64::from(new_h)).round()
                    as i32,
        },
        None => Point {
            x: reference.left,
            y: reference.top,
        },
    };
    Some((
        clamped(new_origin, work, new_w, new_h),
        new_w,
        new_h,
        next_logical,
        next_dpi,
        save,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn negative_coordinates_are_clamped_to_the_left_monitor() {
        let work = Rect {
            left: -1920,
            top: -50,
            right: 0,
            bottom: 1000,
        };
        let (w, h) = size_at(work, 400., 144);
        assert_eq!((w, h), (400, 600));
        let inside = clamped(Point { x: -2010, y: 720 }, work, w, h);
        assert_eq!((inside.x, inside.y), (-1920, 400));
    }
}
