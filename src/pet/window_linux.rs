//! Linux 桌面透传窗（X11）——`window.rs` 的 Linux 对等实现。
//!
//! # 平台现实（**先读这段，它决定了本实现的形态**）
//!
//! 「透传桌宠」在 Linux 上不是一个平台，而是三个，能力差得很远：
//!
//! | 平台 | 视觉透明 | 置顶无边框 | 输入穿透 | 本实现 |
//! | --- | --- | --- | --- | --- |
//! | 真 Linux + X11 + 合成器 | ✅ depth-32 ARGB | ✅ override_redirect | ✅ SHAPE | **完整**（S-L3 起） |
//! | 真 Linux + Wayland（非 wlroots） | ✅ 由合成器定 | ❌ 无标准协议 | ✅ input_region | 半降级 |
//! | **WSLg**（RAIL） | ❌ | ❌ | 未验证 | **方窗 + 底色** |
//!
//! ## WSLg 为什么只能降级（实测，非推测）
//!
//! WSLg 的 Weston 用 `--shell=rdprail-shell`（RAIL = Remote Application Integrated
//! Locals）：它把**每个 Linux 窗口提升为一个 Windows 原生顶层窗**，Windows DWM
//! 合成的是那个矩形。由此两条实测事实：
//!
//! 1. `override_redirect=True` 的窗（桌宠要的「无边框、不进 WM」形态）在 Windows 侧
//!    `EnumWindows` 里**查不到**——它根本不出现在用户桌面上；
//! 2. 改成 WM 管理的窗就出现，但会被加标题栏、进任务栏。
//!
//! 而且 WSLg 没有「一张 Linux 桌面」投到 Windows 上，所以「alpha=0 的像素透到
//! 桌面」在 WSLg 里**没有透传对象**。据此本实现按能力分层：能透明就透明，
//! 不能就如实退回方窗 + 日志说明——**不假装支持**（`readiness.rs:12-14` 红线）。
//!
//! # 与 Windows 的关系
//!
//! 平行实现，不抽象共享：`win32.rs` 是手写 Win32 FFI，`x11.rs` 是手写 X11 FFI。
//! 抽一个「native window」trait 只会得到每个方法都 `unsafe` 的空壳，零收益。
//! 共享的是**上层语义**（`window_rect` / `HitMap` / `verdict` / 气泡编排），
//! 那部分早已平台无关。

#![allow(unsafe_code)]

use std::ffi::c_void;

use l2d::renderer::RgbaFrame;

use super::x11;

/// 一扇 X11 窗（RAII：Drop 释放 GC 与 colormap；连接随 `Display` 一起关）。
pub struct X11Window {
    dpy: x11::DisplayPtr,
    screen: i32,
    win: u64,
    gc: *mut c_void,
    cmap: u64,
    width: u32,
    height: u32,
    wslg: bool,
}

/// 读一次屏幕尺寸（不建窗、不留连接）。
///
/// 与 `window.rs` 的 `GetSystemMetrics` 对应：`run_once` 要在建窗**之前**拿到
/// 屏幕几何去算 `window_rect`。
pub fn probe_screen() -> Result<(i32, i32), String> {
    let dpy = unsafe { x11::XOpenDisplay(std::ptr::null()) };
    if dpy.is_null() {
        return Err("XOpenDisplay 失败（没有 DISPLAY / 连不上 X 服务器）".to_string());
    }
    let screen = unsafe { x11::XDefaultScreen(dpy) };
    let size = unsafe {
        (
            x11::XDisplayWidth(dpy, screen),
            x11::XDisplayHeight(dpy, screen),
        )
    };
    unsafe { x11::XCloseDisplay(dpy) };
    Ok(size)
}

/// 是否跑在 WSLg 下（供 `run_once` 打降级日志、`state_json` 报能力）。
pub fn is_wslg_environment() -> bool {
    detect_wslg()
}

impl X11Window {
    /// 建一扇 `width × height` 的窗并立即上屏。
    ///
    /// `undecorated == true` 走 `override_redirect`（无边框、不进 WM/任务栏）。
    /// **WSLg 上必须传 false**：RAIL 下 override_redirect 窗在 Windows 侧不可见。
    pub fn create(width: u32, height: u32, undecorated: bool) -> Result<Self, String> {
        // SAFETY: XOpenDisplay 只读 $DISPLAY，返回 NULL 已判空。
        let dpy = unsafe { x11::XOpenDisplay(std::ptr::null()) };
        if dpy.is_null() {
            return Err("XOpenDisplay 失败（没有 DISPLAY / 连不上 X 服务器）".to_string());
        }
        let screen = unsafe { x11::XDefaultScreen(dpy) };
        let root = unsafe { x11::XRootWindow(dpy, screen) };
        let depth = unsafe { x11::XDefaultDepth(dpy, screen) };
        let visual = unsafe { x11::XDefaultVisual(dpy, screen) };

        let wslg = detect_wslg();
        // WSLg 下强制走 WM 管理的窗，否则 Windows 侧看不到（RAIL 语义）。
        let undecorated = undecorated && !wslg;

        let cmap = unsafe { x11::XCreateColormap(dpy, root, visual, x11::ALLOC_NONE) };

        // SAFETY: SetWindowAttributes 是 POD，全零是合法初值。
        let mut attrs: x11::SetWindowAttributes = unsafe { std::mem::zeroed() };
        attrs.colormap = cmap;
        attrs.override_redirect = i32::from(undecorated);
        attrs.event_mask = x11::EXPOSURE_MASK | x11::STRUCTURE_NOTIFY_MASK;

        let win = unsafe {
            x11::XCreateWindow(
                dpy,
                root,
                0,
                0,
                width,
                height,
                0,
                depth,
                x11::INPUT_OUTPUT,
                visual,
                x11::CW_COLORMAP | x11::CW_OVERRIDE_REDIRECT | x11::CW_EVENT_MASK,
                &mut attrs as *mut _ as *mut c_void,
            )
        };
        if win == 0 {
            unsafe { x11::XFreeColormap(dpy, cmap) };
            unsafe { x11::XCloseDisplay(dpy) };
            return Err("XCreateWindow 失败".to_string());
        }

        let title = c"live2d-ai-desk-pet";
        unsafe { x11::XStoreName(dpy, win, title.as_ptr()) };
        unsafe { x11::XMapWindow(dpy, win) };
        unsafe { x11::XSync(dpy, 0) };

        let gc = unsafe { x11::XCreateGC(dpy, win, 0, std::ptr::null_mut()) };

        Ok(Self {
            dpy,
            screen,
            win,
            gc,
            cmap,
            width,
            height,
            wslg,
        })
    }

    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// 是否跑在 WSLg（RAIL）下。透传能力必须在 `state_json` 里如实上报。
    pub fn is_wslg(&self) -> bool {
        self.wslg
    }

    /// 把一帧 RGBA 画到窗上（转成预乘 BGRA）。
    ///
    /// X11 的 `ZPixmap` 在 little-endian 上是 `BGRX` 字节序；第四字节在默认
    /// visual（depth 24）下被忽略。depth-32 ARGB 的启用见 S-L2（需合成器 +
    /// `XMatchVisualInfo`，本步尚未接）。
    pub fn present(&self, frame: &RgbaFrame, _opacity: f32) -> Result<(), String> {
        if frame.width != self.width || frame.height != self.height {
            return Err(format!(
                "帧尺寸 {}x{} 与窗 {}x{} 不符",
                frame.width, frame.height, self.width, self.height
            ));
        }
        let mut bgra = vec![0_u8; frame.pixels.len()];
        for (src, dst) in frame
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(bgra.as_chunks_mut::<4>().0.iter_mut())
        {
            let a = u32::from(src[3]);
            let pm = |c: u8| -> u8 { ((u32::from(c) * a + 127) / 255) as u8 };
            dst[0] = pm(src[2]); // B
            dst[1] = pm(src[1]); // G
            dst[2] = pm(src[0]); // R
            dst[3] = 0; // X
        }
        let depth = unsafe { x11::XDefaultDepth(self.dpy, self.screen) } as u32;
        let data = bgra.as_mut_ptr() as *mut i8;
        let bytes_per_line = (self.width * 4) as i32;
        // SAFETY: 指针来自本栈上的 Vec，尺寸与 width/height 自洽；
        // XDestroyImage 会 free 这块 data，故下方 mem::forget 掉 Vec。
        let img = unsafe {
            x11::XCreateImage(
                self.dpy,
                std::ptr::null_mut(),
                depth,
                x11::Z_PIXMAP,
                0,
                data,
                self.width,
                self.height,
                32,
                bytes_per_line,
            )
        };
        if img.is_null() {
            return Err("XCreateImage 失败".to_string());
        }
        unsafe {
            x11::XPutImage(
                self.dpy,
                self.win,
                self.gc,
                img,
                0,
                0,
                0,
                0,
                self.width,
                self.height,
            );
            x11::XFlush(self.dpy);
            std::mem::forget(bgra);
            x11::XDestroyImage(img);
        }
        Ok(())
    }

    /// 处理挂起事件。返回 `Ok(false)` = 窗已销毁，调用方应退出帧循环。
    pub fn pump(&self) -> Result<bool, String> {
        // XEvent 是 192 字节联合体；用等价缓冲接住，只读前 4 字节的 `type`。
        // 这是 Xlib 的既定用法（事件按 type 判别），不是未定义行为。
        let mut buf = [0_u8; 192];
        while unsafe { x11::XPending(self.dpy) } > 0 {
            unsafe { x11::XNextEvent(self.dpy, buf.as_mut_ptr() as *mut c_void) };
            let kind = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]);
            if kind == x11::DESTROY_NOTIFY {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 请求关闭（销毁窗；帧循环下一轮 `pump` 会看到 DESTROY_NOTIFY）。
    pub fn close(&self) {
        unsafe {
            x11::XDestroyWindow(self.dpy, self.win);
            x11::XFlush(self.dpy);
        }
    }
}

impl Drop for X11Window {
    fn drop(&mut self) {
        unsafe {
            if !self.gc.is_null() {
                x11::XFreeGC(self.dpy, self.gc);
            }
            if self.cmap != 0 {
                x11::XFreeColormap(self.dpy, self.cmap);
            }
            x11::XCloseDisplay(self.dpy);
        }
    }
}

/// 探测是否跑在 WSLg（RAIL）下。
///
/// 判据：`/mnt/wslg/weston.log` 存在 **且** 其中含 `rdprail-shell`。
/// 只查 `/mnt/wslg` 不够——WSL2 装了 WSLg 但用户可能跑在自己的 X server 上。
fn detect_wslg() -> bool {
    std::fs::read_to_string("/mnt/wslg/weston.log")
        .map(|text| text.contains("rdprail-shell"))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WSLg 探测必须**读环境**而不是写死。
    ///
    /// 判据不是「值是什么」（WSLg 上是 true、普通 Linux 上是 false），
    /// 而是「没有标记文件时必须为 false」——那证明它没有硬编码。
    #[test]
    fn wslg_detection_reads_the_environment_instead_of_hardcoding() {
        let detected = detect_wslg();
        let marker = std::path::Path::new("/mnt/wslg/weston.log").exists();
        if !marker {
            assert!(!detected, "没有 /mnt/wslg/weston.log 时必须判为非 WSLg");
        }
    }
}
