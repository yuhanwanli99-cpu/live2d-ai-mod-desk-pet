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

use std::sync::{Arc, Mutex};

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

/// 注入槽（ModRuntime::start 时由宿主给的 ModServices 装入）。
///
/// 用进程级槽而不是每次调用都从 ModServices 取：窗线程是**独立 OS 线程**，
/// 拿不到 &mut self；ModServices 本身 Clone（内部全是 Arc），把它克隆一份
/// 存进进程级槽，窗线程就能读。
///
/// # 为什么是 `RwLock<Option<Caps>>` 而不是 `OnceLock<Caps>`
///
/// **这曾是本文件的一个真实 bug**（2026-11-25 自查发现）：用 `OnceLock` 时
/// `CAPS.set()` 第二次调用返回 `Err`，而当时的 `install` 把结果丢了——于是
/// 「宿主停用 Mod → 再启用」之后，`start` 里的第二次 `install` **静默失败**，
/// 窗仍用着**上一次**的能力句柄（旧的 say 出口、旧的 playback 闭包）。
///
/// 更糟的是它不会报错：`state_json` 一切正常，只有行为悄悄不对。
/// 宿主那边 `HostChannels` 是**晚绑定**的（每次现取），本侧却钉死第一次，
/// 这是两侧语义不一致。改成可替换槽即对齐。
///
/// 与 `bridge::install_host` 的 M1R2 修法是同一条教训：**能力槽必须可替换，
/// 最新一次生效**——「只认第一次」在动态装配场景下必然断裂。
static CAPS: std::sync::RwLock<Option<Caps>> = std::sync::RwLock::new(None);
// （`RwLock` 用全限定名，故不在 use 里重复引入。）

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

/// 装载宿主能力（`ModRuntime::start` 里调；**可重复，最新一次生效**）。
///
/// 返回值无意义（保留 `bool` 只为已有调用点不必改）。真正的语义是覆盖：
/// 「停用再启用」时第二次 `install` 必须把旧句柄换掉，否则窗用着上一代能力。
///
/// **不返回错误**：能力缺失不是启动失败——窗会按 `enabled() == false` 如实降级
/// （不开窗 / 不录音 / 不换肤），而 Mod 本身仍算 Running
/// （`readiness.rs:12-14` 的红线：不得假装已就绪）。
pub fn install(caps: Caps) -> bool {
    match CAPS.write() {
        // 覆盖旧值：这是「最新一次生效」的全部实现。
        Ok(mut slot) => {
            *slot = Some(caps);
            true
        }
        // 窗口线程里 panic 过的毒锁不该让 Mod 起不来：取回内值照常覆盖。
        Err(poisoned) => {
            *poisoned.into_inner() = Some(caps);
            true
        }
    }
}

/// 取能力集合；未装载时返回全 `disabled()` 空集（绝不 panic）。
pub fn get() -> Caps {
    CAPS.read()
        .ok()
        .and_then(|slot| slot.clone())
        .unwrap_or_else(Caps::disabled)
}

/// 是否已装载（单测与 `state_json` 的 reason 判定用）。
pub fn installed() -> bool {
    CAPS.read().map(|slot| slot.is_some()).unwrap_or(false)
}

/// 「说一句话」的出口签名（宿主 `SupervisorHandle::say` 的闭包）。
///
/// 与上面五条能力不同：say 走 `ModServices.say_tx`，签名是 `Fn(String) -> bool`。
/// 抽成别名是为 clippy 的 `type_complexity`。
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

    /// **回归（2026-11-25 自查发现并修复）**：能力槽必须**可替换**。
    ///
    /// 曾经用 `OnceLock`，第二次 `install` 静默失败——宿主「停用 → 再启用」
    /// 之后窗仍用着上一次的 `say` 出口与 `playback` 闭包，而且**不报错**。
    /// 这条测试钉住「最新一次生效」。
    #[test]
    fn installing_twice_replaces_capabilities_instead_of_silently_keeping_the_first() {
        // 进程级全局态：与其它 caps 测试串行（同一把锁）。
        let _guard = crate::pet::test_guard();
        // 第一次：全 disabled（模拟宿主没注入任何能力）。
        install(Caps::disabled());
        assert!(!get().launcher.enabled(), "首装 disabled");

        // 第二次：装一个真能用的 launcher（模拟宿主后续补齐能力）。
        let mut caps = Caps::disabled();
        caps.launcher = live2d_ai_mod_system::ModAppLauncher::new(|| {
            Some("http://127.0.0.1:18080/app/".to_string())
        });
        assert!(install(caps), "第二次 install 必须成功（覆盖旧值）");
        assert!(
            get().launcher.enabled(),
            "第二次 install 后必须拿到**新**能力——不能还是第一次那个 disabled"
        );
        assert_eq!(
            get().launcher.open().as_deref(),
            Some("http://127.0.0.1:18080/app/")
        );

        // say 出口同理（M1R2 的「最新一次生效」语义）。
        install_say(Arc::new(|t: String| t == "第一次"));
        assert!(say("第一次"));
        install_say(Arc::new(|t: String| t == "第二次"));
        assert!(say("第二次"), "重装后新闭包生效");
        assert!(!say("第一次"), "旧闭包必须已被替换");
    }
}
