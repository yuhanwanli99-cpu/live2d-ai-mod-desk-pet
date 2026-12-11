//! 聊天窗所有权、位置与布局。
use super::input::{input_proc, poll_submission, submit, text_of};
use super::transcript::{mark_seen, refresh_title, update_text};
use super::*;

const CHAT_W: i32 = 360;
const CHAT_H: i32 = 300;
const SEND_ID: usize = 1001;

pub(in crate::pet) fn screen_rect() -> Option<Rect> {
    let window = with_native(|native| native.chat.map(hwnd))?;
    let mut rect = Rect::default();
    (unsafe { IsWindowVisible(window) != 0 && GetWindowRect(window, &mut rect) != 0 })
        .then_some(rect)
}

pub fn set_pet_hwnd(h: Hwnd) {
    with_native(|native| native.pet = Some(h as usize));
}

/// 角色窗关掉时销毁小窗并同步菜单；EDIT 与字体由父窗 WM_DESTROY 收尾。
pub fn close() {
    let existing = with_native(|native| native.chat.take());
    if let Some(value) = existing {
        unsafe { DestroyWindow(hwnd(value)) };
    }
    with_native(|native| native.pet = None);
    with_native(|native| native.pending = None);
    menu_state::close_chat();
    DIRTY.store(false, Ordering::SeqCst);
}

pub(super) fn current_edit() -> Option<Hwnd> {
    with_native(|native| native.edit.map(hwnd))
}

pub fn translate(message: &mut Msg) -> bool {
    let chat = with_native(|native| native.chat.map(hwnd));
    chat.is_some_and(|window| unsafe { IsDialogMessageW(window, message) != 0 })
}

fn current_dpi(window: Hwnd) -> u32 {
    let dpi = unsafe { GetDpiForWindow(window) };
    if dpi == 0 {
        unsafe { GetDpiForSystem() }
    } else {
        dpi
    }
}

fn resize_edit(parent: Hwnd) {
    let Some(edit) = current_edit() else {
        return;
    };
    let mut client = Rect::default();
    let (input, send) = with_native(|native| (native.input.map(hwnd), native.send.map(hwnd)));
    let controls = dpi_scale(64, current_dpi(parent));
    let button_width = dpi_scale(84, current_dpi(parent));
    unsafe {
        GetClientRect(parent, &mut client);
        let width = (client.right - client.left).max(1);
        let height = (client.bottom - client.top).max(1);
        let history = (height - controls).max(1);
        SetWindowPos(
            edit,
            std::ptr::null_mut(),
            0,
            0,
            width,
            history,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if let (Some(input), Some(send)) = (input, send) {
            let input_width = (width - button_width).max(1);
            SetWindowPos(
                input,
                std::ptr::null_mut(),
                0,
                history,
                input_width,
                controls,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            SetWindowPos(
                send,
                std::ptr::null_mut(),
                input_width,
                history,
                button_width,
                controls,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
}

fn create_chat_font(dpi: u32) -> Handle {
    let face = wide("Microsoft YaHei");
    unsafe {
        CreateFontW(
            -dpi_scale(16, dpi),
            0,
            0,
            0,
            FW_NORMAL,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            0,
            0,
            ANTIALIASED_QUALITY,
            0,
            face.as_ptr(),
        )
    }
}

fn refresh_font(parent: Hwnd) {
    let Some(edit) = current_edit() else {
        return;
    };
    let font = create_chat_font(current_dpi(parent));
    if font.is_null() {
        return;
    }
    let (input, send) = with_native(|native| (native.input.map(hwnd), native.send.map(hwnd)));
    for control in [Some(edit), input, send].into_iter().flatten() {
        unsafe {
            SendMessageW(control, WM_SETFONT, font as usize, 1);
        }
    }
    let old = with_native(|native| native.font.replace(font as usize));
    if let Some(old) = old {
        unsafe { DeleteObject(old as Handle) };
    }
}

unsafe extern "system" fn wnd_proc(
    window: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    match message {
        WM_DESTROY => {
            if !super::super::menu::handoff_pending() {
                super::draft::retain_current();
            }
            if let Some(input) = with_native(|native| native.input.map(hwnd)) {
                let draft = text_of(input);
                with_native(|native| native.draft = draft);
            }
            let font = with_native(|native| {
                native.chat = None;
                native.edit = None;
                native.input = None;
                native.send = None;
                native.shown.clear();
                native.unseen = false;
                native.title.clear();
                native.font.take()
            });
            COMPOSING.store(false, Ordering::Relaxed);
            if let Some(font) = font {
                unsafe { DeleteObject(font as Handle) };
            }
            0
        }
        WM_CLOSE => {
            menu_state::close_chat();
            unsafe { DestroyWindow(window) };
            0
        }
        WM_SIZE => {
            resize_edit(window);
            0
        }
        WM_COMMAND if wparam == SEND_ID => {
            submit();
            0
        }
        WM_DPICHANGED => {
            let suggested = lparam as *const Rect;
            if !suggested.is_null() {
                let rect = unsafe { *suggested };
                unsafe {
                    SetWindowPos(
                        window,
                        std::ptr::null_mut(),
                        rect.left,
                        rect.top,
                        rect.right - rect.left,
                        rect.bottom - rect.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            refresh_font(window);
            resize_edit(window);
            0
        }
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

fn work_area(pet: Hwnd) -> Rect {
    if !pet.is_null()
        && let Some(work) = crate::pet::window::geometry::monitor_work(pet)
    {
        return work;
    }
    let mut work = Rect::default();
    if unsafe { SystemParametersInfoW(SPI_GETWORKAREA, 0, (&mut work as *mut Rect).cast(), 0) } != 0
    {
        return work;
    }
    Rect {
        left: 0,
        top: 0,
        right: unsafe { GetSystemMetrics(SM_CXSCREEN) },
        bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) },
    }
}

fn layout_rect(rect: Rect) -> LayoutRect {
    LayoutRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    }
}

fn create(pet: Hwnd) -> Option<usize> {
    let class_name = wide(CHAT_CLASS_NAME);
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    if instance.is_null() {
        return None;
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
        hbr_background: COLOR_WINDOW_BRUSH,
        lpsz_menu_name: std::ptr::null(),
        lpsz_class_name: class_name.as_ptr(),
        h_icon_sm: std::ptr::null_mut(),
    };
    let registered = unsafe { RegisterClassExW(&wnd_class) } != 0;
    if !registered && last_os().raw_os_error() != Some(1410) {
        tracing::warn!(target: "desk_pet", "简易会话框窗口类注册失败");
        return None;
    }

    let mut pet_rect = Rect::default();
    let has_pet = !pet.is_null() && unsafe { GetWindowRect(pet, &mut pet_rect) } != 0;
    let dpi = current_dpi(pet);
    let placement = chat_layout::place(
        layout_rect(work_area(pet)),
        has_pet.then(|| layout_rect(pet_rect)),
        dpi_scale(CHAT_W, dpi),
        dpi_scale(CHAT_H, dpi),
        dpi_scale(8, dpi),
        dpi_scale(120, dpi),
    );
    let p = placement.rect;
    let title = wide("简易会话");
    let window = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            p.left,
            p.top,
            p.right - p.left,
            p.bottom - p.top,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        )
    };
    if window.is_null() {
        tracing::warn!(target: "desk_pet", "简易会话框创建失败");
        return None;
    }
    let edit_class = wide("EDIT");
    let edit = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            edit_class.as_ptr(),
            std::ptr::null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_TABSTOP
                | WS_VSCROLL
                | ES_MULTILINE
                | ES_AUTOVSCROLL
                | ES_READONLY,
            0,
            0,
            p.right - p.left,
            p.bottom - p.top,
            window,
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        )
    };
    if edit.is_null() {
        tracing::warn!(target: "desk_pet", "只读多行 EDIT 创建失败");
        unsafe { DestroyWindow(window) };
        return None;
    }
    let input = unsafe {
        CreateWindowExW(
            WS_EX_CLIENTEDGE,
            edit_class.as_ptr(),
            std::ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | ES_MULTILINE | ES_AUTOVSCROLL,
            0,
            0,
            1,
            1,
            window,
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        )
    };
    let send = unsafe {
        CreateWindowExW(
            0,
            wide("BUTTON").as_ptr(),
            wide("发送").as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            0,
            0,
            1,
            1,
            window,
            SEND_ID as Hmenu,
            instance,
            std::ptr::null_mut(),
        )
    };
    if input.is_null()
        || send.is_null()
        || unsafe { SetWindowSubclass(input, input_proc, 1, 0) } == 0
    {
        unsafe {
            DestroyWindow(window);
        }
        return None;
    }
    let value = window as usize;
    with_native(|native| {
        native.chat = Some(value);
        native.edit = Some(edit as usize);
        native.input = Some(input as usize);
        native.send = Some(send as usize);
    });
    let (draft, sending) = with_native(|native| (native.draft.clone(), native.pending.is_some()));
    unsafe {
        SetWindowTextW(input, wide(&draft).as_ptr());
        EnableWindow(send, i32::from(!sending));
    }
    LAST_TOPMOST.store(false, Ordering::SeqCst);
    refresh_font(window);
    resize_edit(window);
    update_text();
    unsafe {
        SetFocus(input);
    }
    DIRTY.store(false, Ordering::SeqCst);
    tracing::info!(target: "desk_pet", x = p.left, y = p.top, side = ?placement.side, dpi, "简易会话框已打开（只读 EDIT / 可滚动 / 自动到底）");
    Some(value)
}

/// 每帧一次：按菜单状态开 / 关 / 独立置顶；有新历史时更新并滚到底。
pub fn poll() {
    poll_submission();
    let state = menu_state::get();
    let existing = with_native(|native| native.chat);
    match (state.chat_open, existing) {
        (true, None) => {
            let pet = with_native(|native| native.pet.map(hwnd)).unwrap_or(std::ptr::null_mut());
            create(pet);
        }
        (false, Some(value)) => {
            unsafe { DestroyWindow(hwnd(value)) };
        }
        _ => {}
    }
    let Some(value) = with_native(|native| native.chat) else {
        return;
    };
    if LAST_TOPMOST.swap(state.chat_topmost, Ordering::SeqCst) != state.chat_topmost {
        let after = if state.chat_topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                hwnd(value),
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        tracing::info!(target: "desk_pet", on = state.chat_topmost, "简易会话框置顶");
    }
    mark_seen();
    if DIRTY.swap(false, Ordering::SeqCst) {
        update_text();
    }
    refresh_title();
    super::draft::poll();
}
