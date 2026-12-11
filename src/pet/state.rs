//! 本 Mod 的运行期配置源（S4）：内存里的唯一一份，不再每次读 `mods.json`。
//!
//! # 为什么需要它
//!
//! 宿主时代 `runtime::current_config()` 与 `skin::ensure_loaded()` 各自
//! `read_manifest(mods_path_for_web())` 读一次磁盘。搬进 Mod 后没有路径可读，
//! 而且那样读本来就有个隐性问题：**磁盘与窗线程的内存状态是两份真相**。
//!
//! 现在只有一份：
//!
//! 1. 宿主在 `ModFactory::create(services, config)` 里把配置交进来 →
//!    [`crate::DeskPetRuntime`] 存进 `Arc<RwLock<DeskPetConfig>>`；
//! 2. 同一份 JSON 里的 `skin` 键由 [`install`] 记进本模块；
//! 3. 菜单改配置时先改内存（[`publish`]），再经 `ModOwnConfig` 交给宿主落盘；
//! 4. 窗线程与帧循环一律**只读内存**。
//!
//! 写盘失败不回滚内存——用户看到窗立刻变了，但下次启动会回到旧值；这时
//! 菜单/换肤路径会记 warn（见 `manifest::submit`），不静默。

use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use crate::DeskPetConfig;

struct Slot {
    config: DeskPetConfig,
    /// `mods.desk-pet.config.skin`；`None` = 出厂 `bai`。
    skin: Option<String>,
    #[cfg(windows)]
    placement: Option<super::window::geometry::Placement>,
    #[cfg(windows)]
    tray_enabled: bool,
    #[cfg(windows)]
    wake_hotkey: bool,
    #[cfg(windows)]
    history_enabled: bool,
}

static STATE: OnceLock<Mutex<Slot>> = OnceLock::new();

fn slot() -> &'static Mutex<Slot> {
    STATE.get_or_init(|| {
        Mutex::new(Slot {
            config: DeskPetConfig::default(),
            skin: None,
            #[cfg(windows)]
            placement: None,
            #[cfg(windows)]
            tray_enabled: true,
            #[cfg(windows)]
            wake_hotkey: false,
            #[cfg(windows)]
            history_enabled: false,
        })
    })
}

fn with_slot<R>(f: impl FnOnce(&mut Slot) -> R) -> R {
    match slot().lock() {
        Ok(mut guard) => f(&mut guard),
        // 窗线程里 panic 过的毒锁不该再传染给下一帧：取回内值继续用。
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

/// 启动时装一次（`ModRuntime::start` 调）：配置 + 皮肤都来自宿主交来的那段 JSON。
pub fn install(config: DeskPetConfig, raw_config: &Value) {
    let skin = super::manifest::skin_from_json(raw_config);
    with_slot(|s| {
        s.config = config;
        s.skin = skin;
        #[cfg(windows)]
        {
            s.wake_hotkey = raw_config
                .get("wake_hotkey")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            s.history_enabled = raw_config
                .get("history_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            s.tray_enabled = raw_config
                .get("tray_enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            s.placement = raw_config
                .get("placement")
                .and_then(|value| serde_json::from_value(value.clone()).ok());
        }
    });
}

/// 当前配置（窗线程 / 帧循环读）。
pub fn config() -> DeskPetConfig {
    with_slot(|s| s.config)
}

/// 整份替换（菜单改完配置后调；**不写盘**——写盘由调用方走 `manifest`）。
pub fn publish(config: DeskPetConfig) {
    with_slot(|s| s.config = config);
}

/// 当前皮肤相对路径；`None` = 出厂 `bai`。
pub fn skin() -> Option<String> {
    with_slot(|s| s.skin.clone())
}

/// 记住新皮肤（换肤成功后调；写盘由调用方走 `manifest::save_skin`）。
pub fn set_skin(rel: &str) {
    with_slot(|s| s.skin = Some(rel.to_string()));
}

#[cfg(windows)]
pub(super) fn placement() -> Option<super::window::geometry::Placement> {
    with_slot(|slot| slot.placement.clone())
}

#[cfg(windows)]
pub(super) fn set_placement(placement: super::window::geometry::Placement) {
    with_slot(|slot| slot.placement = Some(placement.clone()));
    super::skin::save_placement(placement);
}

#[cfg(windows)]
pub(super) fn tray_enabled() -> bool {
    with_slot(|slot| slot.tray_enabled)
}

#[cfg(windows)]
pub(super) fn wake_hotkey() -> bool {
    with_slot(|slot| slot.wake_hotkey)
}

#[cfg(windows)]
pub(super) fn history_enabled() -> bool {
    with_slot(|slot| slot.history_enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// **这两条都读写进程级全局态，必须串行。**
    ///
    /// 曾是真实竞态（2026-11-25 自查发现）：`publish_and_set_skin_round_trip`
    /// 在中途断言 `skin() == None`，而 `install_reads_config...` 恰好在此刻
    /// `install` 了带 skin 的 payload，于是前者读到 `Some("neko/...")` 失败。
    /// 40 次全量里有 2 次复现——典型「单跑必过、全量偶发」。
    ///
    /// 用 `crate::pet::test_guard()` 串行化（与 `menu_state` 测试同一把锁）。
    #[test]
    fn install_reads_config_and_skin_from_the_host_payload() {
        let _guard = crate::pet::test_guard();
        install(
            DeskPetConfig {
                opacity: 0.5,
                ..DeskPetConfig::default()
            },
            &json!({"hit": "through", "skin": "neko/runtime/neko.model3.json"}),
        );
        assert_eq!(config().opacity, 0.5);
        assert_eq!(skin().as_deref(), Some("neko/runtime/neko.model3.json"));
    }

    #[test]
    fn publish_and_set_skin_round_trip() {
        let _guard = crate::pet::test_guard();
        install(DeskPetConfig::default(), &json!({}));
        assert_eq!(skin(), None, "没有 skin 键 = 出厂 bai");
        publish(DeskPetConfig {
            hit: crate::config::HitMode::Through,
            ..DeskPetConfig::default()
        });
        assert_eq!(config().hit, crate::config::HitMode::Through);
        set_skin("x/y.model3.json");
        assert_eq!(skin().as_deref(), Some("x/y.model3.json"));
    }
}
