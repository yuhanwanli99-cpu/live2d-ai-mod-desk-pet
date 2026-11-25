//! X11 裸绑定（Linux 侧）——**只有声明，没有策略**。
//!
//! 与 `win32.rs` 同一取舍：**不引 `x11`/`xcb` 的完整 bindings crate**——它们把整个
//! 协议层生成出来（数万行），而本模块只用十来个函数。代价是这些声明要人工核对
//! 签名，故集中在本块、逐条注明来源头文件。
//!
//! 取值来源：`X11/Xlib.h`（本机 `/usr/include/X11/Xlib.h`）、
//! `X11/Xutil.h`（`XVisualInfo` / `XImage`）。
//!
//! **只在 Linux 目标编译**（`pet/mod.rs` 里 `#[cfg(target_os = "linux")]`）。
#![allow(unsafe_code)]

use std::ffi::c_void;

/// `Display *`（Xlib 把连接与屏幕信息都挂在这上面）。
pub type DisplayPtr = *mut c_void;

// ── 核心（Xlib.h） ──
#[link(name = "X11")]
unsafe extern "C" {
    pub fn XOpenDisplay(name: *const i8) -> DisplayPtr;
    pub fn XCloseDisplay(dpy: DisplayPtr) -> i32;
    pub fn XDefaultScreen(dpy: DisplayPtr) -> i32;
    pub fn XRootWindow(dpy: DisplayPtr, screen: i32) -> u64;
    pub fn XDefaultDepth(dpy: DisplayPtr, screen: i32) -> i32;
    pub fn XDefaultVisual(dpy: DisplayPtr, screen: i32) -> *mut c_void;
    /// 根窗宽度（`DisplayWidth` 是宏，这里用与它语义相同的真函数）。
    pub fn XDisplayWidth(dpy: DisplayPtr, screen: i32) -> i32;
    /// 根窗高度。
    pub fn XDisplayHeight(dpy: DisplayPtr, screen: i32) -> i32;
    pub fn XCreateWindow(
        dpy: DisplayPtr,
        parent: u64,
        x: i32,
        y: i32,
        width: u32,
        height: u32,
        border_width: u32,
        depth: i32,
        class: u32,
        visual: *mut c_void,
        valuemask: u64,
        attributes: *mut c_void,
    ) -> u64;
    pub fn XDestroyWindow(dpy: DisplayPtr, win: u64) -> i32;
    pub fn XMapWindow(dpy: DisplayPtr, win: u64) -> i32;
    pub fn XFlush(dpy: DisplayPtr) -> i32;
    pub fn XSync(dpy: DisplayPtr, discard: i32) -> i32;
    pub fn XPending(dpy: DisplayPtr) -> i32;
    pub fn XNextEvent(dpy: DisplayPtr, event: *mut c_void) -> i32;
    pub fn XCreateGC(
        dpy: DisplayPtr,
        drawable: u64,
        valuemask: u64,
        values: *mut c_void,
    ) -> *mut c_void;
    pub fn XFreeGC(dpy: DisplayPtr, gc: *mut c_void) -> i32;
    pub fn XCreateColormap(dpy: DisplayPtr, win: u64, visual: *mut c_void, alloc: i32) -> u64;
    pub fn XFreeColormap(dpy: DisplayPtr, cmap: u64) -> i32;
    pub fn XStoreName(dpy: DisplayPtr, win: u64, name: *const i8) -> i32;
    pub fn XFree(data: *mut c_void) -> i32;
    pub fn XCreateImage(
        dpy: DisplayPtr,
        visual: *mut c_void,
        depth: u32,
        format: i32,
        offset: i32,
        data: *mut i8,
        width: u32,
        height: u32,
        bitmap_pad: i32,
        bytes_per_line: i32,
    ) -> *mut XImage;
    pub fn XPutImage(
        dpy: DisplayPtr,
        drawable: u64,
        gc: *mut c_void,
        image: *mut XImage,
        src_x: i32,
        src_y: i32,
        dest_x: i32,
        dest_y: i32,
        width: u32,
        height: u32,
    ) -> i32;
    pub fn XDestroyImage(image: *mut XImage) -> i32;
}

/// `XVisualInfo`（Xutil.h）。本模块只读 `visual` / `depth`。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct XVisualInfo {
    pub visual: *mut c_void,
    pub visualid: u64,
    pub screen: i32,
    pub depth: i32,
    pub class: i32,
    pub red_mask: u64,
    pub green_mask: u64,
    pub blue_mask: u64,
    pub colormap_size: i32,
    pub bits_per_rgb: i32,
}

/// `XImage`（Xlib.h）。字段顺序是 X11 稳定 ABI。
#[repr(C)]
pub struct XImage {
    pub width: i32,
    pub height: i32,
    pub xoffset: i32,
    pub format: i32,
    pub data: *mut i8,
    pub byte_order: i32,
    pub bitmap_unit: i32,
    pub bitmap_bit_order: i32,
    pub bitmap_pad: i32,
    pub depth: i32,
    pub bytes_per_line: i32,
    pub bits_per_pixel: i32,
    pub red_mask: u64,
    pub green_mask: u64,
    pub blue_mask: u64,
    pub obdata: *mut c_void,
    pub f: [*mut c_void; 6],
}

/// `XSetWindowAttributes`（Xlib.h）的前 15 个字段——本模块只用 colormap /
/// override_redirect / event_mask，其余按布局原样占位以保持偏移正确。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SetWindowAttributes {
    pub background_pixmap: u64,
    pub background_pixel: u64,
    pub border_pixmap: u64,
    pub border_pixel: u64,
    pub bit_gravity: i32,
    pub win_gravity: i32,
    pub backing_store: i32,
    pub backing_planes: u64,
    pub backing_pixel: u64,
    pub save_under: i32,
    pub event_mask: i64,
    pub do_not_propagate_mask: i64,
    pub override_redirect: i32,
    pub colormap: u64,
    pub cursor: u64,
}

// ── 常量（取值见 X.h；用十六进制保留位次信息） ──

/// `CWColormap`
pub const CW_COLORMAP: u64 = 1 << 13;
/// `CWOverrideRedirect`
pub const CW_OVERRIDE_REDIRECT: u64 = 1 << 9;
/// `CWEventMask`
pub const CW_EVENT_MASK: u64 = 1 << 11;

/// `ExposureMask`
pub const EXPOSURE_MASK: i64 = 1 << 15;
/// `StructureNotifyMask`
pub const STRUCTURE_NOTIFY_MASK: i64 = 1 << 17;

/// `InputOutput`（窗类）
pub const INPUT_OUTPUT: u32 = 1;
/// `AllocNone`（colormap 分配方式）
pub const ALLOC_NONE: i32 = 0;
/// `ZPixmap`（XPutImage 的格式）
pub const Z_PIXMAP: i32 = 2;

/// `DestroyNotify`
pub const DESTROY_NOTIFY: i32 = 17;
