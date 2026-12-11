//! 角色画布内空间不足时使用独立的穿透气泡窗。
use super::*;

pub(in crate::pet) struct BubblePopup {
    hwnd: Hwnd,
    dib: Dib,
    frame: RgbaFrame,
    visible: bool,
    key: Option<(i32, i32, u32, String, String)>,
}

unsafe extern "system" fn procedure(
    hwnd: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    if message == WM_NCHITTEST {
        return HTTRANSPARENT;
    }
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn origin(role: Rect, work: Rect, width: i32, height: i32) -> Option<Point> {
    let candidate = [
        ((role.left + role.right - width) / 2, role.top - height),
        (role.right, (role.top + role.bottom - height) / 2),
        (role.left - width, (role.top + role.bottom - height) / 2),
        ((role.left + role.right - width) / 2, role.bottom),
    ];
    let chat = crate::pet::chat::screen_rect();
    for (x, y) in candidate {
        let x = x.clamp(work.left, (work.right - width).max(work.left));
        let y = y.clamp(work.top, (work.bottom - height).max(work.top));
        let free = |other: Rect| {
            x + width <= other.left
                || x >= other.right
                || y + height <= other.top
                || y >= other.bottom
        };
        if free(role) && chat.is_none_or(free) {
            return Some(Point { x, y });
        }
    }
    None
}

impl BubblePopup {
    fn open(owner: Hwnd, width: i32, height: i32, at: Point) -> Option<Self> {
        let dib = Dib::new(width, height).ok()?;
        let class = wide("live2d-ai-desk-bubbles");
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        let mut info: WndClassExW = unsafe { std::mem::zeroed() };
        info.cb_size = std::mem::size_of::<WndClassExW>() as u32;
        info.h_instance = instance;
        info.lpfn_wnd_proc = Some(procedure);
        info.lpsz_class_name = class.as_ptr();
        if unsafe { RegisterClassExW(&info) } == 0 && last_os().raw_os_error() != Some(1410) {
            return None;
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                at.x,
                at.y,
                width,
                height,
                owner,
                std::ptr::null_mut(),
                instance,
                std::ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        Some(Self {
            hwnd,
            dib,
            frame: RgbaFrame {
                width: width as u32,
                height: height as u32,
                pixels: vec![0; width as usize * height as usize * 4],
            },
            visible: false,
            key: None,
        })
    }

    pub(in crate::pet) fn hide(popup: &mut Option<Self>) {
        if let Some(popup) = popup.as_mut().filter(|p| p.visible) {
            unsafe { ShowWindow(popup.hwnd, SW_HIDE) };
            popup.visible = false;
            popup.key = None;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::pet) fn show(
        popup: &mut Option<Self>,
        owner: Hwnd,
        state: &super::super::bubble::BubbleState,
        ai_cache: &mut super::super::bubble::TextCache,
        user_cache: &mut super::super::bubble::TextCache,
        show_user: bool,
        show_ai: bool,
        dpi: u32,
    ) {
        let scale = |px| super::super::bubble_layout::dpi_scale(px, dpi);
        let Some(work) = geometry::monitor_work(owner) else {
            Self::hide(popup);
            return;
        };
        let width = scale(330).min((work.right - work.left).max(1));
        let height = scale(
            if show_ai && state.text().is_some() && show_user && state.user_text().is_some() {
                160
            } else {
                96
            },
        );
        let mut role = Rect::default();
        if unsafe { GetWindowRect(owner, &mut role) } == 0 {
            return;
        }
        let Some(at) = origin(role, work, width, height) else {
            Self::hide(popup);
            return;
        };
        if popup
            .as_ref()
            .is_none_or(|p| p.dib.width != width || p.dib.height != height)
        {
            *popup = Self::open(owner, width, height, at);
        }
        let Some(popup) = popup else {
            return;
        };
        let key = (
            at.x,
            at.y,
            dpi,
            if show_ai {
                state.text().unwrap_or_default().to_owned()
            } else {
                String::new()
            },
            if show_user {
                state.user_text().unwrap_or_default().to_owned()
            } else {
                String::new()
            },
        );
        if popup.key.as_ref() == Some(&key) {
            return;
        }
        popup.frame.pixels.fill(0);
        super::super::bubble::overlay_pair(
            &mut popup.frame,
            state,
            ai_cache,
            user_cache,
            show_user,
            show_ai,
            dpi,
        );
        if popup
            .dib
            .present(popup.hwnd, at, &popup.frame, 1., ChromaMode::Transparent)
            .is_ok()
        {
            popup.key = Some(key);
            if !popup.visible {
                unsafe { ShowWindow(popup.hwnd, SW_SHOWNOACTIVATE) };
                popup.visible = true;
            }
        }
    }
}

impl Drop for BubblePopup {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}
