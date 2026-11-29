//! 宠物窗的运行态与重复开关（2026-11-17「先进网页，再切桌宠」）。
//!
//! - `RUNNING` 防止连点开出第二扇窗，也保证「关窗 → 再开窗」串行化
//!   （旧窗 `Companion::drop` 会 `close_events`，未收尾就开新窗会互相清通道）；
//! - `PET_HWND` 供 `mode=web` / 右键菜单用 `PostMessageW(WM_CLOSE)` 复用现成的
//!   `WM_CLOSE → WM_DESTROY → WM_QUIT` 退出链，不新造停止协议；
//! - `HTTP_PORT` 由 `start_server` 绑定成功后注入，用来拼 `/app/` 地址；
//! - `WINDOW_OPENED` / `WINDOW_RECT` / `LAST_ERROR`（S6）：独立进程包
//!   `POST /ready` 与 `FAIL window_failed` 的依据。**线程活着不等于窗开成功**
//!   （皮套包缺失 / GPU 失败时线程也会走完 catch_unwind 再退出），所以另立一个
//!   只有窗真建出来才置位的标志，并记下失败详情给进程入口用。
//!
//! # S5 迁移差异：生命周期由 `ModRuntime` 驱动
//!
//! 宿主时代开窗有三条入口（`--desk-pet`、`mods.json` enabled、`mode=pet`），
//! 前两条都住在宿主。现在缺省入口只有一个：**宿主启用本 Mod** ⇒
//! `ModRuntime::start` 拉起窗线程。`mode=pet`（网页 ↔ 桌宠切换）仍是运行时
//! 命令，走 `ModRuntime::command`。
//!
//! 窗线程启动后会先 `readiness.wait_ready(...)` 等宿主 HTTP 就绪：窗里的
//! 「回到网页」与 ASR 都要端口可用，早开无益。等不到就**如实报错退出**，
//! 不假装开了窗（`readiness.rs:12-14` 的红线）。

#![allow(unsafe_code)]
// 单元测试期 `desk_pet::mode::apply` 走纯决策分支、不真开窗，开窗侧的函数
// 因此在本 target 下没有调用者；生产 target 里它们都由路由 / 菜单驱动。
#![cfg_attr(test, allow(dead_code))]

#[cfg(windows)]
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};

/// 窗线程是否活着（防连点开出第二扇窗；`--desk-pet` 与 mode=pet 共用）。
static RUNNING: AtomicBool = AtomicBool::new(false);
/// 真实绑定端口：`start_server` 注入，供「回到网页」拼 `/app/` 地址。
static HTTP_PORT: AtomicU16 = AtomicU16::new(0);
/// 当前窗的 HWND（指针转 usize 存，避免 `*mut c_void` 的 Send/Sync 问题）。
#[cfg(windows)]
static PET_HWND: Mutex<Option<usize>> = Mutex::new(None);

pub fn set_http_port(port: u16) {
    HTTP_PORT.store(port, Ordering::SeqCst);
}

pub fn http_port() -> u16 {
    HTTP_PORT.load(Ordering::SeqCst)
}

pub fn is_running() -> bool {
    RUNNING.load(Ordering::SeqCst)
}

/// 窗线程是否已经把窗**真正建出来**（S6：`POST /ready` 的 `window.opened` 依据）。
///
/// `RUNNING` 只表示线程在：皮套包缺失 / 离屏渲染器失败时线程同样存在（在
/// 收尾或已退出前的一瞬），拿它上报「窗口已开」就是谎报。
static WINDOW_OPENED: AtomicBool = AtomicBool::new(false);
/// 窗矩形 `(x, y, width, height)`：ready 上报与排障日志用（窗线程写）。
static WINDOW_RECT: Mutex<Option<(i32, i32, i32, i32)>> = Mutex::new(None);
/// 最近一次开窗失败详情：`FAIL window_failed: ...` 的 message 依据。
/// 不清空到下一次 spawn 之前——调用方要在窗线程退出后还能读到原因。
static LAST_ERROR: Mutex<Option<String>> = Mutex::new(None);

pub fn window_opened() -> bool {
    WINDOW_OPENED.load(Ordering::SeqCst)
}

pub fn window_rect() -> Option<(i32, i32, i32, i32)> {
    WINDOW_RECT.lock().ok().and_then(|slot| *slot)
}

pub fn last_window_error() -> Option<String> {
    LAST_ERROR.lock().ok().and_then(|slot| slot.clone())
}

/// 窗真建出来之后由 `window.rs` / `window_linux_run.rs` 调（**不是**线程启动就调）。
pub fn mark_window_opened(x: i32, y: i32, width: i32, height: i32) {
    if let Ok(mut slot) = WINDOW_RECT.lock() {
        *slot = Some((x, y, width, height));
    }
    WINDOW_OPENED.store(true, Ordering::SeqCst);
}

fn record_window_error(error: &str) {
    if let Ok(mut slot) = LAST_ERROR.lock() {
        *slot = Some(error.to_string());
    }
}

/// 每次 spawn 前复位诊断态（上次失败的 LAST_ERROR 不该冒充这次的原因）。
fn clear_window_diagnostics() {
    WINDOW_OPENED.store(false, Ordering::SeqCst);
    if let Ok(mut slot) = WINDOW_RECT.lock() {
        *slot = None;
    }
    if let Ok(mut slot) = LAST_ERROR.lock() {
        *slot = None;
    }
}

#[cfg(windows)]
pub fn set_hwnd(hwnd: *mut c_void) {
    if let Ok(mut slot) = PET_HWND.lock() {
        *slot = Some(hwnd as usize);
    }
}

#[cfg(windows)]
pub fn clear_hwnd() {
    if let Ok(mut slot) = PET_HWND.lock() {
        *slot = None;
    }
}

#[cfg(windows)]
fn pet_hwnd() -> Option<*mut c_void> {
    PET_HWND
        .lock()
        .ok()
        .and_then(|slot| *slot)
        .map(|v| v as *mut c_void)
}

/// 当前配置（S4 起读内存里那一份，不再每次读 `mods.json`）。
/// mode=pet 现取，不写盘。
pub fn current_config() -> crate::config::DeskPetConfig {
    super::state::config()
}

/// mode=pet：窗不在就开一扇（已在运行则幂等）。
pub fn open_pet() -> Result<(), String> {
    if is_running() {
        return Ok(());
    }
    // 「窗没开起来」要能同步回报：皮套包缺失是最常见的失败，先查这一项。
    // 与 window.rs 共用 `skin::model_path()`：当前皮肤不存在时不能被
    // 出厂 bai 的存在性蒙混过去。
    let Some(model3) = super::skin::model_path() else {
        return Err("模型目录能力不可用（宿主未注入 ModModelCatalog），无法开窗".to_string());
    };
    if !model3.is_file() {
        return Err(format!("皮套包不存在（{}）", model3.display()));
    }
    spawn_pet_thread(current_config())
}

/// 关窗后等线程收尾的最长时间。
///
/// `WM_CLOSE` 到 `run_once` 返回之间要做 renderer 析构等收尾，通常几十毫秒；
/// 5 秒是「确实卡住了」的判定线。
pub const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// mode=web / 右键菜单：关掉宠物窗（走现成的 WM_CLOSE → WM_DESTROY 退出链）。
/// 窗本来就不在时返回 false，调用方仍可照常打开浏览器。
///
/// # 为什么要等 `RUNNING` 落下（S6 修）
///
/// 原来只 `PostMessageW(WM_CLOSE)` 就返回。于是「停用 → 立刻启用」会命中
/// `spawn_pet_thread` 的 `compare_exchange`，拿到 `Err("正在运行（或正在退出）")`，
/// 而 `start()` 只记一条 error 仍返回 Ok —— **用户看到「启用成功」但窗没开**。
///
/// 现在发完消息**有界等待**线程真正把 `RUNNING` 放掉（由 `RunningGuard` 的 Drop
/// 完成）。等不到只记一条 warn，不阻塞调用方——关窗永远是尽力而为。
#[cfg(windows)]
pub fn close_pet() -> bool {
    let Some(hwnd) = pet_hwnd() else {
        return false;
    };
    let posted = unsafe { super::win32::PostMessageW(hwnd, super::win32::WM_CLOSE, 0, 0) != 0 };
    if !posted {
        return false;
    }
    wait_until_closed(CLOSE_WAIT);
    true
}

/// 轮询等待窗线程收尾（`RUNNING` 转 false）。返回是否在时限内收尾。
///
/// 轮询而非 join：窗线程句柄没保存（`spawn` 的 `JoinHandle` 被丢弃），
/// 而且这里跑在宿主 HTTP 线程上，**不能无限等**。10ms 粒度足够——收尾通常在
/// 几十毫秒内完成，5 秒上限只用于把「卡死」与「还在收尾」区分开。
#[cfg(windows)]
fn wait_until_closed(timeout: std::time::Duration) -> bool {
    let deadline = std::time::Instant::now() + timeout;
    while is_running() {
        if std::time::Instant::now() >= deadline {
            tracing::warn!(
                target: "desk_pet",
                "关窗后 {}ms 内线程未收尾；下次启用可能被「正在运行」挡住",
                timeout.as_millis()
            );
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

#[cfg(not(windows))]
pub fn close_pet() -> bool {
    false
}

/// 等宿主 HTTP 就绪的最长时间。
///
/// 取 30 秒：宿主 `start_server` 在同一次进程启动里完成 bind，通常毫秒级；
/// 真的等不到（例如装配顺序变了）就该报错退出，而不是挂一个没端口的窗。
pub const READINESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// `RUNNING` 的 RAII 守卫（Windows 窗线程内持有）。
///
/// # 为什么不用手工 `store(false)`
///
/// 曾经是「在每个早退路径上手动复位」：readiness 失败处一处、正常结束时一处、
/// `spawn` 失败处一处。审计发现 `readiness_for_pet()` 调用**在 `catch_unwind` 之外**
/// ——它一旦 panic，线程直接 unwind，`RUNNING` 永久为 `true`，此后
/// `spawn_pet_thread` 恒返回「正在运行」、`open_pet` 恒早退 `Ok(())`，
/// **这扇窗到进程退出为止再也打不开**，而且不报错。
///
/// RAII 让「未来新增的任何退出路径」自动正确，不必每次 review 逐个 `return` 数。
/// 跨平台：Windows 与 Linux 的窗线程都需要它。
#[cfg(any(windows, target_os = "linux"))]
struct RunningGuard;

#[cfg(any(windows, target_os = "linux"))]
impl Drop for RunningGuard {
    fn drop(&mut self) {
        // 顺序有意义：先撤原生窗句柄槽（否则 `close_pet` 可能对已死的窗发消息），
        // 再放 RUNNING（mode=pet 靠它判断能否重开）。
        // HWND 槽只有 Windows 有；Linux 侧的窗是 RAII（`X11Window::drop` 自己收尾）。
        #[cfg(windows)]
        clear_hwnd();
        // S6：窗已不在了，窗口诊断态跟着落下来（LAST_ERROR 保留给调用方读）。
        WINDOW_OPENED.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = WINDOW_RECT.lock() {
            *slot = None;
        }
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// 起 `desk-pet` 线程（Windows）；非 Windows 返回「仅 Windows」。
///
/// `ModRuntime::start` 与 `mode=pet` 都走这一条。
pub fn spawn_pet_thread(pet_config: crate::config::DeskPetConfig) -> Result<(), String> {
    #[cfg(windows)]
    {
        if RUNNING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("宠物窗正在运行（或正在退出）".to_string());
        }
        let spawned = std::thread::Builder::new()
            .name("desk-pet".to_string())
            .spawn(move || {
                // **第一件事**就持有守卫：之后无论怎么退（早退 / panic / 正常），
                // `RUNNING` 与 HWND 槽都会在 Drop 里复位。
                let _guard = RunningGuard;
                clear_window_diagnostics();

                // 用 catch_unwind 包住**整段**（含 readiness 等待）：以前只包了
                // `run_once`，readiness 那一行在保护之外。
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // S5：先等宿主 HTTP 就绪（窗里的「回到网页」与端口要用）。
                    // 等不到就如实退出——不假装开了窗。
                    let Some(ready) = super::caps::readiness_for_pet() else {
                        tracing::error!(
                            target: "desk_pet",
                            "宿主 HTTP 未就绪（等不到端口），宠物窗不打开"
                        );
                        record_window_error("宿主 HTTP 未就绪（等不到端口）");
                        return Ok(());
                    };
                    set_http_port(ready.port);
                    super::window::run_once(pet_config)
                }));
                match outcome {
                    Ok(Ok(())) => {
                        tracing::info!(target: "desk_pet", "宠物窗已关闭；HTTP 服务继续");
                    }
                    Ok(Err(e)) => {
                        record_window_error(&e);
                        tracing::error!(target: "desk_pet", "宠物窗未打开/已退出：{e}（HTTP 服务继续）");
                    }
                    Err(_) => {
                        record_window_error("宠物窗线程 panic");
                        tracing::error!(target: "desk_pet", "宠物窗线程 panic（已捕获；HTTP 服务继续）");
                    }
                }
                // `_guard` 在此之后 Drop → 自动 clear_hwnd + RUNNING=false。
            });
        match spawned {
            Ok(_) => Ok(()),
            Err(e) => {
                RUNNING.store(false, Ordering::SeqCst);
                Err(format!("宠物窗线程起不来：{e}"))
            }
        }
    }
    // ── Linux（X11）：与 Windows 同一套生命周期，只换窗口原语 ──
    //
    // 与上面 Windows 分支**逻辑同形**（compare_exchange 占位 → 线程内等
    // readiness → catch_unwind 包住整段 → RunningGuard 兜底复位），差异只在
    // `run_once` 的实现文件。将来若加第三个平台，照这个形状再写一段即可。
    #[cfg(target_os = "linux")]
    {
        if RUNNING
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return Err("宠物窗正在运行（或正在退出）".to_string());
        }
        let spawned = std::thread::Builder::new()
            .name("desk-pet".to_string())
            .spawn(move || {
                let _guard = RunningGuard;
                clear_window_diagnostics();
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let Some(ready) = super::caps::readiness_for_pet() else {
                        tracing::error!(
                            target: "desk_pet",
                            "宿主 HTTP 未就绪（等不到端口），宠物窗不打开"
                        );
                        record_window_error("宿主 HTTP 未就绪（等不到端口）");
                        return Ok(());
                    };
                    set_http_port(ready.port);
                    super::window_linux_run::run_once(pet_config)
                }));
                match outcome {
                    Ok(Ok(())) => {
                        tracing::info!(target: "desk_pet", "宠物窗已关闭；HTTP 服务继续");
                    }
                    Ok(Err(e)) => {
                        record_window_error(&e);
                        tracing::error!(target: "desk_pet", "宠物窗未打开/已退出：{e}（HTTP 服务继续）");
                    }
                    Err(_) => {
                        record_window_error("宠物窗线程 panic");
                        tracing::error!(target: "desk_pet", "宠物窗线程 panic（已捕获；HTTP 服务继续）");
                    }
                }
            });
        match spawned {
            Ok(_) => Ok(()),
            Err(e) => {
                RUNNING.store(false, Ordering::SeqCst);
                Err(format!("宠物窗线程起不来：{e}"))
            }
        }
    }
    // 其它平台（macOS 等）：明确不支持，不假装。
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = pet_config;
        Err("桌宠窗目前只支持 Windows 与 Linux（X11）".to_string())
    }
}
