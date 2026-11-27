//! `desk-pet` schema 2 进程包的最小可执行入口（C2 / M4 出包用）。
//!
//! 为什么需要它：`live2d-ai-mod-desk-pet` 是 **lib crate**（窗子系统在
//! `src/pet/`，由宿主进程内的 `ModRuntime` 拉起）。真正的进程型 Mod 需要
//! 一个独立 exe，本文件就是那个入口的最小实现：
//!
//! - 建一扇**真实 Win32 窗口**（Popup + 置顶，右下角 320x480，浅色背景）；
//! - 在 stdout 打**单独一行** `READY`（宿主 `mod_external::ExternalProc` 的就绪判据）；
//! - 进消息循环，直到窗口被关闭或进程被宿主 kill。
//!
//! 边界：这不是完整的桌宠运行时迁移（见 c2-m4-real/spike.md）。真正的桌宠窗
//! 依赖宿主注入的 `Caps`（播放快照 / ASR / 模型目录 / 自有配置），属 S6 进程协议
//! 工作；本入口只证明「同一份仓能出真实 Win32 发行物，并且满足 schema 2 进程
//! 包的安装 / 就绪 / 替换 / 卸载生命周期」。
#![allow(unsafe_code)]

#[cfg(not(windows))]
fn main() {
    // 仅 Windows 包会用到；非 Windows 保留一个可编译的空壳，避免 `cargo test` 破。
    println!("desk-pet process-mod stub (non-windows build)");
}

#[cfg(windows)]
fn main() {
    win::run();
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Hbrush = *mut c_void;
    type Hicon = *mut c_void;
    type Hcursor = *mut c_void;

    #[repr(C)]
    struct WndClassW {
        style: u32,
        lpfn_wnd_proc: Option<unsafe extern "system" fn(Hwnd, u32, usize, isize) -> isize>,
        cb_cls_extra: i32,
        cb_wnd_extra: i32,
        h_instance: Hinstance,
        h_icon: Hicon,
        h_cursor: Hcursor,
        hbr_background: Hbrush,
        lpsz_menu_name: *const u16,
        lpsz_class_name: *const u16,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
        l_private: u32,
    }

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_BORDER: u32 = 0x0080_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WM_DESTROY: u32 = 0x0002;
    const SW_SHOW: i32 = 5;
    const SM_CXSCREEN: i32 = 0;
    const SM_CYSCREEN: i32 = 1;
    const COLOR_WINDOW: i32 = 5;
    const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;

    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Hinstance;
        fn RegisterClassW(class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: *mut c_void,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
        fn UpdateWindow(hwnd: Hwnd) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn DefWindowProcW(hwnd: Hwnd, msg: u32, wp: usize, lp: isize) -> isize;
        fn PostQuitMessage(code: i32);
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn GetSystemMetrics(index: i32) -> i32;
        fn SetWindowTextW(hwnd: Hwnd, text: *const u16) -> i32;
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: Hwnd,
        msg: u32,
        wp: usize,
        lp: isize,
    ) -> isize {
        if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
            return 0;
        }
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
    }

    /// UTF-16 + NUL 终止。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 出包版本（`DESK_PET_PKG_VERSION` 在编译期注入；A=1.0.0 / B=2.0.0）。
    const PKG_VERSION: &str = match option_env!("DESK_PET_PKG_VERSION") {
        Some(v) => v,
        None => "dev",
    };

    pub fn run() {
        let class_name = wide("Live2DAiDeskPetProcessMod");
        let title = wide(&format!(
            "Live2D-Ai 桌宠（schema 2 进程包 v{PKG_VERSION}）"
        ));
        let instance = unsafe { GetModuleHandleW(null()) };
        let class = WndClassW {
            style: 0,
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: null_mut(),
            h_cursor: null_mut(),
            hbr_background: (COLOR_WINDOW + 1) as usize as Hbrush,
            lpsz_menu_name: null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        let registered = unsafe { RegisterClassW(&class) };
        if registered == 0 {
            eprintln!("FAIL desk-pet: RegisterClassW 失败");
            println!("FAIL RegisterClassW");
            return;
        }
        let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        let (w, h) = (320, 480);
        let x = (sw - w - 40).max(0);
        let y = (sh - h - 80).max(0);
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                class_name.as_ptr(),
                title.as_ptr(),
                WS_POPUP | WS_VISIBLE | WS_BORDER,
                if sw > 0 { x } else { CW_USEDEFAULT },
                if sh > 0 { y } else { CW_USEDEFAULT },
                w,
                h,
                null_mut(),
                null_mut(),
                instance,
                null_mut(),
            )
        };
        if hwnd.is_null() {
            eprintln!("FAIL desk-pet: CreateWindowExW 失败");
            println!("FAIL CreateWindowExW");
            return;
        }
        unsafe {
            let _ = SetWindowTextW(hwnd, title.as_ptr());
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
        }
        // 宿主就绪判据：stdout 上单独一行 READY（见 mod_external::ExternalProc::poll）。
        println!("PKG_VERSION={PKG_VERSION}");
        println!("READY");
        let mut msg = Msg {
            hwnd: null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt_x: 0,
            pt_y: 0,
            l_private: 0,
        };
        loop {
            let got = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
            if got <= 0 {
                break;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                let _ = DispatchMessageW(&msg);
            }
        }
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
