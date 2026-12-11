//! 桌宠窗子系统（D1 迁移，S2–S5）。
//!
//! 本目录承接原宿主 `crates/live2d-ai-desktop/src/desk_pet/` 的全部代码。按迁移
//! 计划分步搬入（`docs/audit/2026-11-24-desk-pet-mod-boundary/DESIGN-desk-pet-migration.md` §7）：
//!
//! | 层 | 文件 | 平台 |
//! | --- | --- | --- |
//! | 纯函数层（S2） | `bubble_layout` / `chat_layout` / `chat_history` / `menu_state` / `bubble` / `talk` / `live` / `capture` | 全平台（Linux 单测真跑） |
//! | Win32 绑定层（S3） | `win32` / `window` / `hit` 平台段 / `bubble_text` / `chat` / `menu` | 仅 `cfg(windows)` |
//! | 驱动与生命周期（S4/S5） | `bridge` / `skin` / `runtime` / `companion` / `mode` / `manifest` | 全平台 + Win32 |
//!
//! # 配置类型
//!
//! 宿主原本有 `desk_pet/config.rs` 的 `PetConfig`，本 crate 有 `crate::DeskPetConfig`。
//! 两者是**同一张表**（同四个键、同缺省、同边界）。迁移后**只用一份**
//! `crate::DeskPetConfig`——宿主那份留在宿主仅供未迁移路径使用，S6 随宿主
//! `desk_pet/` 一起删除。**禁止**再引入第二个配置类型。
//!
//! # 失败语义（从宿主原样继承，硬约束）
//!
//! 宠物窗是**旁路**：无桌面 / 无 GPU / 皮套包缺失 / Win32 调用失败，一律只
//! `tracing::error!(target: "desk_pet", …)`，**宿主 HTTP 服务继续、进程退出码不变**。
//! 窗口线程带 `catch_unwind` 兜底，且从不 unwrap 到服务线程上。

// **迁移窗口期的临时豁免（S2–S4），S5 必须删掉这一行。**
//
// 纯函数层（S2）已搬入并通过单测，但还没有生产调用方——要等 S3 的 Win32 层
// 与本 mod 的帧循环接线，S5 再由 `ModRuntime::start` 拉起整条链。在此之前
// 非测试目标里它们确实无人调用，`dead_code` 是真实情况。
//
// 这里**不用** `cfg_attr(not(windows), ...)`：一开始只豁免了 Linux，结果
// `--target x86_64-pc-windows-gnu` 上冒出 93 条 unused 警告——迁移中「一边
// 干净一边脏」比两边都脏更容易被忽略。统一豁免、统一在 S5 删除。
//
// 删除判据：S5 完成后 `cargo check --all-targets`（两侧目标）零 unused 警告。
#![allow(dead_code)]

use l2d::renderer::RgbaFrame;

/// 窗线程 ↔ 宿主的唯一接线点。
pub(crate) mod bridge;
/// 气泡状态机与矩形填充（纯判定段）。
pub(crate) mod bubble;
/// 气泡几何（DPI 缩放、双泡堆叠、bbox 定位）。
mod bubble_layout;
/// 宿主能力接缝（S4）：playback / speech / catalog / own-config / launcher。
pub(crate) mod caps;
/// OBS 捕获：透明 / 绿幕 DIB 合成（纯函数段）。
mod capture;
/// 简易会话框（仅 Windows）。
#[cfg(windows)]
mod chat;
/// 窗线程每帧编排（仅 Windows）。
#[cfg(windows)]
mod companion;
#[cfg(windows)]
mod expression;
mod interaction;
/// `mods.desk-pet.config` 的写回（S4 起走宿主 ModOwnConfig）。
pub(crate) mod manifest;
/// 六组右键菜单（仅 Windows）。
#[cfg(windows)]
mod menu;
/// 「先进网页，再切桌宠」的模式切换。
pub(crate) mod mode;
#[cfg(windows)]
mod model_picker;
#[cfg(windows)]
mod model_watch;
/// 窗线程与 HWND 槽（非 Windows 也编译：`start`/`shutdown` 要如实报「仅 Windows」）。
pub(crate) mod runtime;
/// 换肤（S4 起走宿主 ModModelCatalog）。
pub(crate) mod skin;
/// 运行期配置源（S4）：内存里的唯一一份，不再每次读 mods.json。
pub(crate) mod state;
#[cfg(windows)]
mod tray_win;
/// Win32 裸绑定（仅 Windows）。
#[cfg(windows)]
mod win32;
/// Linux 窗口实现（仅 Linux）。与 `window` 平行。
#[cfg(target_os = "linux")]
pub(crate) mod window_linux;
/// Linux 窗线程主体（仅 Linux）。与 `window::run_once` 平行。
#[cfg(target_os = "linux")]
pub(crate) mod window_linux_run;
mod window_state;
/// X11 裸绑定（仅 Linux）。与 `win32` 平行，不抽象共享。
#[cfg(target_os = "linux")]
pub(crate) mod x11;
/// 真开窗的 E2E（`#[ignore]`，需真 X 服务器 + 显式开关）。
#[cfg(all(test, target_os = "linux"))]
#[path = "x11_e2e_tests.rs"]
mod x11_e2e_tests;

// 探针与集成测试用的最小公开面（生产路径走 `runtime`，不经过这些）。
#[cfg(windows)]
pub(crate) use chat::install_shared_draft;

pub use caps::{Caps, install as install_caps, install_readiness, install_say};

// ── 进程型入口（S6 / M4）的最小公开面 ──────────────────────────────
//
// `standalone` 只需要这几个函数，不把 `pub(crate)` 的 `runtime` / `skin` /
// `bridge` 整块公开。这里**只做转发**，不改任何既有行为：
//
// - `run_pet_window` / `close_pet` / `is_running`：窗生命周期（`runtime` 的既有实现）；
// - `window_opened` / `window_rect` / `last_window_error`：进程包 ready 上报与
//   `FAIL window_failed` 的依据（S6 新增的诊断槽，见 `runtime.rs`）；
// - `install_frontend_hub`：把本地 hub 装进 `bridge`（事件泵 → 气泡）；
// - `model_path`：开窗前查皮套包是否存在（`model_unavailable` 的依据）。

/// 拉起宠物窗线程（立即返回；窗是否真的开出来看 [`window_opened`]）。
pub fn run_pet_window(config: crate::config::DeskPetConfig) -> Result<(), String> {
    runtime::spawn_pet_thread(config)
}

/// 关掉宠物窗（走现成的 `WM_CLOSE` 退出链；窗本来不在返回 `false`）。
pub fn close_pet() -> bool {
    runtime::close_pet()
}

/// 窗线程是否还活着（防连点 / 关窗收尾判定）。
pub fn is_running() -> bool {
    runtime::is_running()
}

/// 窗是否**真的建出来**（线程活着不等于窗开成功）。
pub fn window_opened() -> bool {
    runtime::window_opened()
}

/// 当前窗矩形 `(x, y, width, height)`；窗没开时为 `None`。
///
/// 名字带 `current_` 前缀：本模块另有纯函数 [`window_rect`]（按屏幕尺寸算布局），
/// 两者不是一回事，别让调用方误用。
pub fn current_window_rect() -> Option<(i32, i32, i32, i32)> {
    runtime::window_rect()
}

/// 最近一次开窗失败详情（`FAIL window_failed: ...` 的 message）。
pub fn last_window_error() -> Option<String> {
    runtime::last_window_error()
}

/// 装本地前端事件 hub（WS 事件泵 `publish` 到它，窗线程从它订阅）。
pub fn install_frontend_hub(hub: std::sync::Arc<live2d_ai_mod_system::FrontendEventHub>) {
    bridge::install_frontend_hub(hub);
}

/// 当前皮肤对应的 `model3.json` 绝对路径；模型目录能力不可用时 `None`。
pub fn model_path() -> Option<std::path::PathBuf> {
    skin::model_path()
}

/// Linux 开窗入口（仅 Linux）：`runtime` 用，也在 `examples/` 探针里用。
///
/// 单独暴露一个 `pub` 包装而不是把 `window_linux_run` 整个公开：模块内部
/// 还有帧循环常量与钩子，那些不该成为外部 API。
#[cfg(target_os = "linux")]
pub fn run_once_linux(config: crate::config::DeskPetConfig) -> Result<(), String> {
    window_linux_run::run_once(config)
}
/// Win32 窗口策略（仅 Windows）。
#[cfg(windows)]
mod window;

/// 简易会话框的历史（与气泡省略策略分离）。
mod chat_history;
/// 简易会话框的跨平台放置。
mod chat_layout;
/// 命中与拖动（S2 只搬纯采样/判定；Win32 段随 S3）。
pub(crate) mod hit;
/// 帧循环读的运行配置（置顶 / 透明度 / 命中 / 窗高）。
mod live;
/// 六组右键菜单的状态与命令表。
pub(crate) mod menu_state;
/// 「按住说话」分界状态机与 WAV 编码（纯判定段）。
pub(crate) mod talk;

/// 进程级测试互斥：`menu_state` 等模块读写**进程内的全局态**，而 `cargo test`
/// 默认在同一二进制里**多线程并行**跑。不加锁时两条测试会互相踩
/// （一边的 `reset` 把另一边刚拨好的状态抹掉，表现为「单跑必过、全量偶发失败」）。
///
/// 取这把锁；调用方必须把返回值绑到一个活到测试结束的变量上
/// （`let _guard = test_guard();`），否则锁在语句末尾就放掉了。
///
/// 一条测试 panic 后锁会中毒：取回内值继续，避免**一次失败连坐后面所有测试**。
#[cfg(test)]
pub(crate) fn test_guard() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    match LOCK.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// bai 画布 4000×6000 ⇒ 宽:高 = 2:3（与几何配合，像素不拉伸）。
pub const CANVAS_ASPECT_W_OVER_H: f32 = 2.0 / 3.0;
/// 右下角留边的最小值（像素）。
pub const MARGIN_MIN_PX: i32 = 24;
/// 缩进屏幕时的最小边下限（只为避免 0/负尺寸，不参与构图）。
const MIN_SIDE_PX: i32 = 16;

/// 窗高比例的历史常量名（0.4.3 rc.2 的构图旋钮）。
///
/// 现在由配置键 `height_ratio` 覆盖（钳位在 0.25..=0.9，见 `crate::config`）；
/// 本常量只是缺省值的别名，保留旧名是为了 `docs/versions/0.4.md` 的记述仍能对上号。
#[allow(dead_code)]
pub const WINDOW_SCREEN_HEIGHT_RATIO: f32 = crate::config::HEIGHT_RATIO_DEFAULT;

const _: () = assert!(crate::config::HEIGHT_RATIO_DEFAULT == 0.75_f32);
const _: () = assert!(crate::config::HEIGHT_RATIO_MIN == 0.25_f32);
const _: () = assert!(crate::config::HEIGHT_RATIO_MAX == 0.9_f32);

/// 窗口矩形 `(x, y, width, height)`（屏幕像素，左上角原点）。
pub fn window_rect(screen_w: i32, screen_h: i32, height_ratio: f32) -> (i32, i32, i32, i32) {
    let sw = screen_w.max(1);
    let sh = screen_h.max(1);
    let margin = (sh / 40).max(MARGIN_MIN_PX);
    let ratio = if height_ratio.is_finite() {
        height_ratio.clamp(
            crate::config::HEIGHT_RATIO_MIN,
            crate::config::HEIGHT_RATIO_MAX,
        )
    } else {
        crate::config::HEIGHT_RATIO_DEFAULT
    };
    let mut height = (sh as f32 * ratio).round() as i32;
    let mut width = (height as f32 * CANVAS_ASPECT_W_OVER_H).round() as i32;
    let max_w = (sw - 2 * margin).max(MIN_SIDE_PX);
    let max_h = (sh - 2 * margin).max(MIN_SIDE_PX);
    if width > max_w {
        let scale = max_w as f32 / width as f32;
        width = max_w;
        height = (height as f32 * scale).round() as i32;
    }
    if height > max_h {
        let scale = max_h as f32 / height as f32;
        height = max_h;
        width = (width as f32 * scale).round() as i32;
    }
    let width = width.max(1);
    let height = height.max(1);
    let x = (sw - width - margin).max(0);
    let y = (sh - height - margin).max(0);
    (x, y, width, height)
}

/// 直通 alpha 的 RGBA 帧 → **预乘 BGRA**（Windows 分层窗 AC_SRC_ALPHA 要求）。
pub fn fill_premultiplied_bgra(frame: &RgbaFrame, out: &mut [u8]) {
    assert_eq!(
        out.len(),
        frame.pixels.len(),
        "预乘目标长度必须等于 RGBA 字节数"
    );
    for (src, dst) in frame
        .pixels
        .as_chunks::<4>()
        .0
        .iter()
        .zip(out.as_chunks_mut::<4>().0.iter_mut())
    {
        let alpha = u32::from(src[3]);
        let premultiply = |channel: u8| -> u8 { ((u32::from(channel) * alpha + 127) / 255) as u8 };
        dst[0] = premultiply(src[2]); // B
        dst[1] = premultiply(src[1]); // G
        dst[2] = premultiply(src[0]); // R
        dst[3] = src[3]; // A
    }
}

/// `hit = window`（调试）专用：把整帧 alpha 的下限抬到 1。
pub fn raise_alpha_floor_for_window_mode(frame: &mut RgbaFrame) {
    for pixel in frame.pixels.as_chunks_mut::<4>().0 {
        pixel[3] = pixel[3].max(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_rect_is_three_quarters_height_twothirds_width_at_bottom_right() {
        assert_eq!(
            window_rect(1920, 1080, WINDOW_SCREEN_HEIGHT_RATIO),
            (1353, 243, 540, 810)
        );
        assert_eq!(
            window_rect(3840, 2160, WINDOW_SCREEN_HEIGHT_RATIO),
            (2706, 486, 1080, 1620)
        );
    }

    #[test]
    fn window_rect_follows_configured_height_ratio() {
        assert_eq!(window_rect(1920, 1080, 0.4), (1605, 621, 288, 432));
        assert_eq!(window_rect(1920, 1080, 0.9), (1245, 81, 648, 972));
        assert_eq!(window_rect(1920, 1080, 5.0), window_rect(1920, 1080, 0.9));
        assert_eq!(
            window_rect(1920, 1080, f32::NAN),
            window_rect(1920, 1080, WINDOW_SCREEN_HEIGHT_RATIO)
        );
    }

    #[test]
    fn window_rect_never_goes_negative_or_off_screen() {
        for (sw, sh) in [(800, 600), (320, 240), (100, 100), (1, 1), (0, 0)] {
            let (x, y, w, h) = window_rect(sw, sh, WINDOW_SCREEN_HEIGHT_RATIO);
            assert!(w >= 1 && h >= 1, "尺寸必须为正: {sw}x{sh} → {w}x{h}");
            assert!(x >= 0 && y >= 0, "坐标必须非负: {sw}x{sh} → ({x},{y})");
            assert!(
                x + w <= sw.max(1) && y + h <= sh.max(1),
                "整扇窗必须留在屏幕内: {sw}x{sh} → ({x},{y},{w},{h})"
            );
        }
    }

    #[test]
    fn premultiply_is_bgra_round_to_nearest() {
        let frame = RgbaFrame {
            width: 3,
            height: 1,
            pixels: vec![
                255, 0, 0, 128, // R=255,A=128 → B/G=0, R=(255*128+127)/255=128
                10, 20, 30, 0, // 全透明 → 三个分量全 0
                10, 20, 30, 255, // 不透明 → BGRA 换位
            ],
        };
        let mut out = vec![0_u8; frame.pixels.len()];
        fill_premultiplied_bgra(&frame, &mut out);
        assert_eq!(&out[0..4], &[0, 0, 128, 128]);
        assert_eq!(&out[4..8], &[0, 0, 0, 0]);
        assert_eq!(&out[8..12], &[30, 20, 10, 255]);
    }

    #[test]
    fn premultiply_rounds_instead_of_truncating() {
        let frame = RgbaFrame {
            width: 1,
            height: 1,
            pixels: vec![1, 1, 1, 128],
        };
        let mut out = vec![0_u8; 4];
        fill_premultiplied_bgra(&frame, &mut out);
        assert_eq!(out, vec![1, 1, 1, 128]);
    }

    #[test]
    fn window_mode_alpha_floor_only_raises_zero_alpha() {
        let mut frame = RgbaFrame {
            width: 2,
            height: 1,
            pixels: vec![10, 20, 30, 0, 10, 20, 30, 200],
        };
        raise_alpha_floor_for_window_mode(&mut frame);
        assert_eq!(&frame.pixels[0..4], &[10, 20, 30, 1]);
        assert_eq!(&frame.pixels[4..8], &[10, 20, 30, 200]);
    }

    #[test]
    #[should_panic(expected = "预乘目标长度")]
    fn premultiply_rejects_wrong_length() {
        let frame = RgbaFrame {
            width: 1,
            height: 1,
            pixels: vec![1, 2, 3, 4],
        };
        let mut out = vec![0_u8; 3];
        fill_premultiplied_bgra(&frame, &mut out);
    }
}
