//! 可搜索模型列表，和角色窗口共享消息线程。
#![allow(unsafe_code)]

use super::win32::*;
use std::cell::RefCell;

const SEARCH: usize = 11;
const LIST: usize = 12;
const CHOOSE: usize = 13;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_ADDSTRING: u32 = 0x0180;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETCURSEL: u32 = 0x0186;

#[derive(Default)]
struct Picker {
    window: usize,
    search: usize,
    list: usize,
    source: Vec<(String, String)>,
    matched: Vec<usize>,
}

thread_local! {
    static PICKER: RefCell<Picker> = RefCell::new(Picker::default());
}

fn wide_match(filter: &str, name: &str, path: &str) -> bool {
    filter
        .split_whitespace()
        .all(|term| name.to_lowercase().contains(term) || path.to_lowercase().contains(term))
}

fn filter() {
    let (search, list) = PICKER.with_borrow(|p| (p.search as Hwnd, p.list as Hwnd));
    if search.is_null() || list.is_null() {
        return;
    }
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(search, buf.as_mut_ptr(), buf.len() as i32) }.max(0);
    let filter = String::from_utf16_lossy(&buf[..n as usize]).to_lowercase();
    let names = PICKER.with_borrow_mut(|p| {
        p.matched = p
            .source
            .iter()
            .enumerate()
            .filter(|(_, (name, path))| wide_match(&filter, name, path))
            .map(|(i, _)| i)
            .collect();
        p.matched
            .iter()
            .map(|&i| format!("{}  ·  {}", p.source[i].0, p.source[i].1))
            .collect::<Vec<_>>()
    });
    unsafe {
        SendMessageW(list, LB_RESETCONTENT, 0, 0);
        for name in names {
            SendMessageW(list, LB_ADDSTRING, 0, wide(&name).as_ptr() as isize);
        }
        SendMessageW(list, LB_SETCURSEL, 0, 0);
    }
}

unsafe extern "system" fn procedure(
    hwnd: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    match message {
        WM_COMMAND => {
            let id = wparam & 0xffff;
            let code = wparam >> 16;
            if id == SEARCH && code == 0x0300 {
                filter();
            }
            if id == CHOOSE || (id == LIST && code == 2) {
                let list = PICKER.with_borrow(|p| p.list as Hwnd);
                let index = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) };
                let item = PICKER.with_borrow(|p| {
                    p.matched
                        .get(index as usize)
                        .and_then(|&i| p.source.get(i))
                        .cloned()
                });
                if let Some((_, path)) = item {
                    super::skin::select(&path);
                    unsafe { DestroyWindow(hwnd) };
                }
            }
            0
        }
        WM_DESTROY => {
            PICKER.set(Picker::default());
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

pub(super) fn translate(message: &mut Msg) -> bool {
    let hwnd = PICKER.with_borrow(|p| p.window as Hwnd);
    !hwnd.is_null() && unsafe { IsDialogMessageW(hwnd, message) != 0 }
}

pub(super) fn open(owner: Hwnd, skins: &[(String, String)]) {
    let existing = PICKER.with_borrow(|p| p.window as Hwnd);
    if !existing.is_null() {
        unsafe { SetForegroundWindow(existing) };
        return;
    }
    let class = wide("live2d-ai-desk-model-picker");
    let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
    let mut definition: WndClassExW = unsafe { std::mem::zeroed() };
    definition.cb_size = std::mem::size_of::<WndClassExW>() as u32;
    definition.lpfn_wnd_proc = Some(procedure);
    definition.h_instance = instance;
    definition.hbr_background = 6 as Handle;
    definition.lpsz_class_name = class.as_ptr();
    let ok = unsafe { RegisterClassExW(&definition) };
    if ok == 0 && last_os().raw_os_error() != Some(1410) {
        return;
    }
    let mut rect = Rect::default();
    unsafe { GetWindowRect(owner, &mut rect) };
    let dpi = unsafe { GetDpiForWindow(owner) };
    let px = |value| super::bubble_layout::dpi_scale(value, dpi);
    let work = super::window::geometry::monitor_work(owner).unwrap_or(rect);
    let w = px(460).min((work.right - work.left).max(1));
    let h = px(345).min((work.bottom - work.top).max(1));
    let x = rect.left.clamp(work.left, (work.right - w).max(work.left));
    let y = rect.top.clamp(work.top, (work.bottom - h).max(work.top));
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            wide("搜索桌宠模型").as_ptr(),
            0x00c80000,
            x,
            y,
            w,
            h,
            owner,
            std::ptr::null_mut(),
            instance,
            std::ptr::null_mut(),
        )
    };
    if hwnd.is_null() {
        return;
    }
    let mut client = Rect::default();
    unsafe { GetClientRect(hwnd, &mut client) };
    let child = |class: &str, text: &str, id: usize, style: u32, top: i32, height: i32| unsafe {
        CreateWindowExW(
            0,
            wide(class).as_ptr(),
            wide(text).as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | style,
            px(8),
            top,
            (client.right - px(16)).max(1),
            height.max(1),
            hwnd,
            id as Hmenu,
            instance,
            std::ptr::null_mut(),
        )
    };
    let search = child(
        "EDIT",
        "",
        SEARCH,
        WS_BORDER | ES_AUTOHSCROLL,
        px(8),
        px(28),
    );
    let list = child(
        "LISTBOX",
        "",
        LIST,
        WS_BORDER | WS_VSCROLL | 1,
        px(42),
        client.bottom - px(85),
    );
    let button = child(
        "BUTTON",
        "应用模型",
        CHOOSE,
        1,
        client.bottom - px(36),
        px(28),
    );
    if search.is_null() || list.is_null() || button.is_null() {
        unsafe { DestroyWindow(hwnd) };
        return;
    }
    PICKER.set(Picker {
        window: hwnd as usize,
        search: search as usize,
        list: list as usize,
        source: skins.to_vec(),
        matched: Vec::new(),
    });
    filter();
    unsafe {
        SendMessageW(hwnd, 0x0401, CHOOSE, 0);
        ShowWindow(hwnd, 5);
        SetFocus(search);
    }
}

#[cfg(test)]
mod tests {
    use super::wide_match;
    #[test]
    fn search_matches_name_and_relative_path() {
        assert!(wide_match("白 bai", "小白", "bai/runtime/bai.model3.json"));
        assert!(!wide_match(
            "白 fish",
            "小白",
            "bai/runtime/bai.model3.json"
        ));
    }
}
