//! Explorer 托盘入口，由角色窗口线程注册并清理。
#![allow(unsafe_code)]

use std::cell::Cell;

use super::win32::*;

const CALLBACK: u32 = 0x8000 + 44;
const ICON_ID: u32 = 1;
const ADD: u32 = 0;
const DELETE: u32 = 2;

#[repr(C)]
struct Icon {
    size: u32,
    window: Hwnd,
    id: u32,
    flags: u32,
    callback: u32,
    icon: Handle,
    tooltip: [u16; 128],
    state: u32,
    state_mask: u32,
    info: [u16; 256],
    version_or_timeout: u32,
    title: [u16; 64],
    info_flags: u32,
    guid: [u32; 4],
    balloon_icon: Handle,
}

#[link(name = "shell32")]
unsafe extern "system" {
    fn Shell_NotifyIconW(action: u32, icon: *mut Icon) -> Bool;
}

thread_local! {
    static TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
}

pub(super) struct Tray(Hwnd);

impl Tray {
    pub(super) fn new(hwnd: Hwnd) -> Self {
        let message = unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        TASKBAR_CREATED.set(message);
        install(hwnd);
        Self(hwnd)
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        TASKBAR_CREATED.set(0);
        notify(DELETE, self.0);
    }
}

/// 可选 Ctrl+Alt+F10，单独注册，失败时保留托盘。
pub(super) struct WakeHotkey(Hwnd);

const WAKE_ID: usize = 0x5a1;

impl WakeHotkey {
    pub(super) fn register(hwnd: Hwnd) -> Option<Self> {
        const CTRL_ALT_NO_REPEAT: u32 = 0x4003;
        const F10: u32 = 0x79;
        if unsafe { RegisterHotKey(hwnd, WAKE_ID as i32, CTRL_ALT_NO_REPEAT, F10) } == 0 {
            tracing::warn!(target: "desk_pet", "桌宠快捷键注册失败，可使用托盘或启动器");
            return None;
        }
        Some(Self(hwnd))
    }
}

impl Drop for WakeHotkey {
    fn drop(&mut self) {
        unsafe { UnregisterHotKey(self.0, WAKE_ID as i32) };
    }
}

fn install(hwnd: Hwnd) {
    if !notify(ADD, hwnd) {
        tracing::warn!(target: "desk_pet", "托盘图标注册失败，可从启动器恢复角色");
    }
}

fn notify(action: u32, window: Hwnd) -> bool {
    let mut icon: Icon = unsafe { std::mem::zeroed() };
    icon.size = std::mem::size_of::<Icon>() as u32;
    icon.window = window;
    icon.id = ICON_ID;
    if action == ADD {
        icon.flags = 1 | 2 | 4;
        icon.callback = CALLBACK;
        icon.icon = unsafe { LoadIconW(std::ptr::null_mut(), 32512 as *const u16) };
        let text = wide("Live2D-Ai 桌宠");
        icon.tooltip[..text.len()].copy_from_slice(&text);
    }
    unsafe { Shell_NotifyIconW(action, &mut icon) != 0 }
}

pub(super) fn handle(hwnd: Hwnd, message: u32, wparam: Wparam, lparam: Lparam) -> bool {
    if message == WM_HOTKEY && wparam == WAKE_ID {
        unsafe {
            SendMessageW(hwnd, WM_REVEAL_PET, 0, 0);
        }
        return true;
    }
    if message != 0 && message == TASKBAR_CREATED.get() {
        install(hwnd);
        return true;
    }
    if message != CALLBACK || wparam != ICON_ID as usize {
        return false;
    }
    match lparam as u32 {
        WM_LBUTTONDBLCLK => unsafe {
            SendMessageW(hwnd, WM_REVEAL_PET, 0, 0);
        },
        WM_RBUTTONUP | WM_CONTEXTMENU => {
            let mut at = Point::default();
            if unsafe { GetCursorPos(&mut at) } != 0 {
                super::menu::show_at(hwnd, at);
            }
        }
        _ => {}
    }
    true
}
