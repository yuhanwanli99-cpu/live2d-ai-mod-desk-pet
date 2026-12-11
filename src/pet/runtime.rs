//! 桌宠窗口线程入口与生命周期快照。

#![allow(unsafe_code)]
// 单元测试期 `desk_pet::mode::apply` 走纯决策分支、不真开窗，开窗侧的函数
// 因此在本 target 下没有调用者；生产 target 里它们都由路由 / 菜单驱动。
#![cfg_attr(test, allow(dead_code))]

#[cfg(windows)]
use std::ffi::c_void;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Mutex, OnceLock};

use super::window_state::{Generation, Phase, WindowRect, WindowState};

static HTTP_PORT: AtomicU16 = AtomicU16::new(0);
static WINDOW: OnceLock<Mutex<WindowState>> = OnceLock::new();

fn with_window<T>(f: impl FnOnce(&mut WindowState) -> T) -> T {
    let mut state = WINDOW
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    f(&mut state)
}

pub fn set_http_port(port: u16) {
    HTTP_PORT.store(port, Ordering::SeqCst);
}

pub fn http_port() -> u16 {
    HTTP_PORT.load(Ordering::SeqCst)
}

pub fn is_running() -> bool {
    with_window(|state| state.phase != Phase::Closed)
}

pub fn generation() -> Generation {
    with_window(|state| state.generation)
}

pub fn accepts(generation: Generation) -> bool {
    with_window(|state| state.accepts(generation))
}

pub fn is_closing() -> bool {
    with_window(|state| state.phase == Phase::Closing)
}

pub fn window_opened() -> bool {
    with_window(|state| matches!(state.phase, Phase::Visible | Phase::Hidden))
}

pub fn window_rect() -> Option<WindowRect> {
    with_window(|state| state.rect)
}

pub fn last_window_error() -> Option<String> {
    with_window(|state| state.error.clone())
}

pub fn mark_window_opened(x: i32, y: i32, width: i32, height: i32) -> bool {
    with_window(|state| state.opened((x, y, width, height)))
}

pub fn update_rect(x: i32, y: i32, width: i32, height: i32) {
    with_window(|state| {
        if state.rect.is_some() {
            state.rect = Some((x, y, width, height));
        }
    });
}

pub fn set_visible(visible: bool) {
    with_window(|state| state.set_visible(visible));
}

fn record_window_error(error: &str) {
    with_window(|state| state.error = Some(error.to_string()));
}

#[cfg(windows)]
pub fn set_hwnd(hwnd: *mut c_void) {
    with_window(|state| state.hwnd = Some(hwnd as usize));
}

#[cfg(windows)]
pub fn clear_hwnd() {
    with_window(|state| state.hwnd = None);
}

#[cfg(windows)]
pub fn begin_close() {
    with_window(|state| state.close(state.generation));
}

pub fn current_config() -> crate::config::DeskPetConfig {
    super::state::config()
}

pub fn open_pet() -> Result<(), String> {
    if !is_running() {
        let model =
            super::skin::model_path().ok_or_else(|| "模型目录能力不可用，无法开窗".to_string())?;
        if !model.is_file() {
            return Err(format!("皮套包不存在（{}）", model.display()));
        }
        spawn_pet_thread(current_config())?;
    }
    let generation = generation();
    let deadline = std::time::Instant::now() + CLOSE_WAIT;
    loop {
        let phase = with_window(|state| {
            if state.generation != generation {
                return Phase::Closed;
            }
            #[cfg(windows)]
            if state.phase == Phase::Hidden
                && let Some(hwnd) = state.hwnd
            {
                unsafe {
                    super::win32::PostMessageW(
                        hwnd as *mut c_void,
                        super::win32::WM_REVEAL_PET,
                        generation,
                        0,
                    );
                }
            }
            state.phase
        });
        match phase {
            Phase::Visible => return Ok(()),
            Phase::Closed | Phase::Closing => {
                return Err(last_window_error().unwrap_or_else(|| "角色窗口已关闭".to_string()));
            }
            Phase::Opening | Phase::Hidden => {}
        }
        if std::time::Instant::now() >= deadline {
            return Err("角色窗口尚未显示，可从启动器重试".to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

pub const CLOSE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
pub const READINESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// 可在首帧前取消；已经建窗时只投递带代次的消息。
pub fn close_pet() -> bool {
    let target = with_window(|state| {
        let generation = state.generation;
        if !state.close(generation) {
            return None;
        }
        #[cfg(windows)]
        if let Some(hwnd) = state.hwnd {
            unsafe {
                super::win32::PostMessageW(
                    hwnd as *mut c_void,
                    super::win32::WM_CLOSE,
                    generation,
                    0,
                );
            }
        }
        Some(generation)
    });
    let Some(generation) = target else {
        return false;
    };
    let deadline = std::time::Instant::now() + CLOSE_WAIT;
    while with_window(|state| state.generation == generation && state.phase != Phase::Closed) {
        if std::time::Instant::now() >= deadline {
            tracing::warn!(target: "desk_pet", "关窗后线程未在时限内收尾");
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

#[cfg(any(windows, target_os = "linux"))]
struct RunningGuard(Generation);

#[cfg(any(windows, target_os = "linux"))]
impl Drop for RunningGuard {
    fn drop(&mut self) {
        with_window(|state| state.finish(self.0));
    }
}

pub fn spawn_pet_thread(pet_config: crate::config::DeskPetConfig) -> Result<(), String> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        let generation = with_window(WindowState::begin)
            .ok_or_else(|| "宠物窗正在运行（或正在退出）".to_string())?;
        let spawned = std::thread::Builder::new()
            .name("desk-pet".to_string())
            .spawn(move || {
                let _guard = RunningGuard(generation);
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let Some(ready) = super::caps::readiness_for_pet() else {
                        return Err("宿主 HTTP 未就绪（等不到端口）".to_string());
                    };
                    if is_closing() {
                        return Ok(());
                    }
                    set_http_port(ready.port);
                    #[cfg(windows)]
                    return super::window::run_once(pet_config);
                    #[cfg(target_os = "linux")]
                    return super::window_linux_run::run_once(pet_config);
                }));
                let error = match outcome {
                    Ok(Ok(())) => return,
                    Ok(Err(error)) => error,
                    Err(_) => "宠物窗线程 panic".to_string(),
                };
                record_window_error(&error);
                tracing::error!(target: "desk_pet", "宠物窗未打开或已退出：{error}");
            });
        if let Err(error) = spawned {
            let error = format!("宠物窗线程起不来：{error}");
            record_window_error(&error);
            with_window(|state| state.finish(generation));
            return Err(error);
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = pet_config;
        Err("桌宠窗目前只支持 Windows 与 Linux（X11）".to_string())
    }
}
