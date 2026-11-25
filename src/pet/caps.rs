//! 宿主能力接缝（S4）：本 Mod 只通过这些句柄与宿主交互。
//!
//! # 为什么需要这一层
//!
//! 迁移前，窗代码住在宿主 crate 里，于是它是**唯一**能随手 crate::web_api:: /
//! crate::mod_registry:: / crate::audio:: / live2d_ai_runtime::asr:: 的那段代码
//! ——那正是「桌宠是宿主的一部分」的直接后果。搬进 Mod 后依赖方向必须翻过来：
//! **Mod 到契约层**，宿主实现由 ModServices 注入。
//!
//! 本模块把那 5 条宿主耦合收成 5 个句柄：
//!
//! | 原来直接调的宿主 API | 现在走的能力 | 宿主保留什么 |
//! | --- | --- | --- |
//! | crate::audio::MouthSnapshot / cpal 输出快照 | ModPlayback | 真实输出电平与会话状态 |
//! | live2d_ai_runtime::asr::deepseek::transcribe + 自读密钥 | ModSpeechRecognizer | 密钥 / URL / 超时（明文永不出宿主） |
//! | crate::web_api::model_root::* | ModModelCatalog | 唯一模型根裁决 |
//! | crate::mod_registry::submit_global | ModOwnConfig | mods.json 单写者与原子写盘 |
//! | crate::browser::open_app | ModAppLauncher | /app/ URL 与端口 |

use std::sync::{Arc, Mutex, OnceLock};

use live2d_ai_mod_system::{
    HostReadiness, HostReady, ModAppLauncher, ModModelCatalog, ModOwnConfig, ModPlayback,
    ModSpeechRecognizer,
};

/// 宿主 HTTP 就绪信号（`ModServices.readiness`）。
///
/// 与另外五条能力分开存：它**不是**能力句柄而是「等一个事件」，需要桥成
/// 一个简单方法（[`readiness_for_pet`]）给窗线程用。
static READINESS: Mutex<Option<HostReadiness>> = Mutex::new(None);

/// 装宿主 readiness（`ModRuntime::start` 调）。
pub fn install_readiness(readiness: HostReadiness) {
    match READINESS.lock() {
        Ok(mut g) => *g = Some(readiness),
        Err(poisoned) => *poisoned.into_inner() = Some(readiness),
    }
}

/// 给窗线程用：等宿主 HTTP 就绪，最多 [`crate::pet::runtime::READINESS_TIMEOUT`]。
///
/// 返回 `None` = 等不到（超时 / 宿主没注入）——调用方必须**如实报错退出**，
/// 不得开一扇没有端口的窗（`readiness.rs:12-14` 的红线）。
pub fn readiness_for_pet() -> Option<HostReady> {
    let readiness = READINESS.lock().ok().and_then(|g| g.clone())?;
    readiness.wait_ready(crate::pet::runtime::READINESS_TIMEOUT)
}

/// 注入槽（ModRuntime::start 时由宿主给的 ModServices 装载一次）。
///
/// 用 OnceLock 而不是每次调用都从 ModServices 取：窗线程是**独立 OS 线程**，
/// 拿不到 &mut self；ModServices 本身 Clone（内部全是 Arc），把它克隆一份
/// 存进进程级槽，窗线程就能读。
static CAPS: OnceLock<Caps> = OnceLock::new();

/// 宿主能力集合（每个都可能是 disabled()——**必须**按 enabled() 如实降级）。
#[derive(Clone)]
pub struct Caps {
    pub playback: ModPlayback,
    pub speech: ModSpeechRecognizer,
    pub catalog: ModModelCatalog,
    pub own_config: ModOwnConfig,
    pub launcher: ModAppLauncher,
}

impl Caps {
    /// 从宿主注入的 ModServices 取出本 Mod 用得到的五条能力。
    pub fn from_services(services: &live2d_ai_mod_system::ModServices) -> Self {
        Self {
            playback: services.playback.clone(),
            speech: services.speech.clone(),
            catalog: services.model_catalog.clone(),
            own_config: services.own_config.clone(),
            launcher: services.app_launcher.clone(),
        }
    }

    /// 全部不可用的空集合（单测与「宿主没注入」时用）。
    pub fn disabled() -> Self {
        Self {
            playback: ModPlayback::disabled(),
            speech: ModSpeechRecognizer::disabled(),
            catalog: ModModelCatalog::disabled(),
            own_config: ModOwnConfig::disabled(),
            launcher: ModAppLauncher::disabled(),
        }
    }
}

/// 装载宿主能力（ModRuntime::start 里调一次；重复调用只保留第一次）。
///
/// 返回是否首次装载。**不返回错误**：能力缺失不是启动失败——窗会按
/// enabled() == false 如实降级（不开窗 / 不录音 / 不换肤），而 Mod 本身
/// 仍算 Running（readiness.rs:12-14 的红线：不得假装已就绪）。
pub fn install(caps: Caps) -> bool {
    CAPS.set(caps).is_ok()
}

/// 取能力集合；未装载时返回全 disabled() 空集（绝不 panic）。
pub fn get() -> Caps {
    CAPS.get().cloned().unwrap_or_else(Caps::disabled)
}

/// 是否已装载（单测与 state_json 的 reason 判定用）。
pub fn installed() -> bool {
    CAPS.get().is_some()
}

/// 「说一句话」的出口（宿主 SupervisorHandle::say 的闭包）。
///
/// 与上面五条能力不同：say 走 ModServices.say_tx，签名是 Fn(String) -> bool。
/// 「说一句话」的出口签名（clippy type_complexity：抽成别名）。
pub type SayFn = Arc<dyn Fn(String) -> bool + Send + Sync>;

static SAY: Mutex<Option<SayFn>> = Mutex::new(None);

/// 注入 say 出口（ModRuntime::start 里与 install 一起调）。
pub fn install_say(f: SayFn) {
    match SAY.lock() {
        Ok(mut g) => *g = Some(f),
        Err(poisoned) => *poisoned.into_inner() = Some(f),
    }
}

/// 进程内「说一句话」：没装时返回 false，调用方只记日志。
pub fn say(text: &str) -> bool {
    // 只 clone Arc 再调用：不在锁内调宿主闭包，避免任何潜在的重入死锁。
    SAY.lock()
        .ok()
        .and_then(|g| g.as_ref().cloned())
        .is_some_and(|f| f(text.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未装载时是**全 disabled**，且 say 如实返回 false——不得 panic、
    /// 不得假装成功（readiness.rs:12-14 的同一条红线）。
    #[test]
    fn uninstalled_capabilities_degrade_honestly() {
        let caps = Caps::disabled();
        assert!(!caps.playback.enabled());
        assert!(!caps.speech.enabled());
        assert!(!caps.catalog.enabled());
        assert!(!caps.own_config.enabled());
        assert!(!caps.launcher.enabled());
        assert_eq!(
            caps.playback.read().mouth_level,
            None,
            "没有真实输出就不报电平"
        );
        assert!(!caps.playback.read().playback_active);
        assert!(caps.catalog.catalog().is_none(), "能力不可用 != 目录为空");
        assert!(caps.launcher.open().is_none());
    }
}
