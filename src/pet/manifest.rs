//! `mods.desk-pet.config` 的读取与写回（S4 起走宿主能力，不再自己读写文件）。
//!
//! # 迁移前后的区别
//!
//! 宿主时代本模块做三件事：读 `mods.json`、解析 `mods.desk-pet.config`、
//! 经 `crate::mod_registry::submit_global` 入队写回。搬进 Mod 后前两件**不需要了**：
//!
//! - **读**：宿主在 `ModFactory::create(services, config)` 里把
//!   `mods.desk-pet.config` 那段 JSON 直接交进来（[`crate::DeskPetConfig::from_json`]）。
//!   本 crate 不持路径、不读文件——少一条能绕过宿主的入口。
//! - **写**：走宿主能力 [`live2d_ai_mod_system::ModOwnConfig`]，由宿主的单写者
//!   线程合并 + 原子写盘。这**保留**了 M1R 那条纪律的实质：全局只有一个写者。
//!
//! # 为什么不保留「未安装则回退直写」
//!
//! 宿主版有一条回退分支（`GlobalSubmit::NotInstalled` 时自己 `std::fs::write`），
//! 那是为单测与「非 web 上下文」留的。在 Mod 里这条回退**没有存在理由**：
//! 本 crate 根本不知道该写哪个路径，而凭空猜一个就是双写者。所以：
//! 能力不可用 ⇒ 如实返回 `false`，调用方（菜单 / 换肤）上报失败，
//! 与 `readiness.rs:12-14` 的「不得假装已就绪」同一条红线。

use serde_json::Value;

use crate::DeskPetConfig;

/// 本 Mod 的稳定 id（与 `DESCRIPTOR.id` 一致）。
pub const DESK_PET_ID: &str = "desk-pet";

/// `mods.desk-pet.config.skin`（缺键 / 坏类型 / 空串 → `None` = 出厂 bai）。
pub fn skin_from_json(config: &Value) -> Option<String> {
    config
        .get("skin")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// 把四个配置键写回 `mods.desk-pet.config`（其它键由宿主 writer 保留）。
///
/// 返回 `false` = **未写盘**：或者能力不可用（宿主没注入 `ModOwnConfig`），
/// 或者提交被拒（单在飞下的第二笔 / writer 队列关门）。调用方必须上报，
/// 不得静默当成功。
pub fn save_config(config: &DeskPetConfig) -> bool {
    let patch = serde_json::json!({
        "hit": config.hit.as_str(),
        "opacity": config.opacity,
        "always_on_top": config.always_on_top,
        "height_ratio": config.height_ratio,
    });
    submit(patch)
}

/// 只写当前皮肤；四个配置键与任何其它键一字不动。
///
/// 返回语义同 [`save_config`]。
pub fn save_skin(skin_rel: &str) -> bool {
    submit(serde_json::json!({ "skin": skin_rel }))
}

/// 提交一笔 config patch 给宿主单写者。
///
/// 能力不可用是**如实失败**，不是「静默成功」——见模块头注。
pub(super) fn submit(patch: Value) -> bool {
    let own_config = super::caps::get().own_config;
    if !own_config.enabled() {
        tracing::warn!(
            target: "desk_pet",
            "宿主未注入 ModOwnConfig：本次配置未写盘（不自行直写，避免出现第二个写者）"
        );
        return false;
    }
    match own_config.submit(patch) {
        Some(_seq) => true,
        None => {
            tracing::warn!(
                target: "desk_pet",
                "own-config 提交被拒（队列满 / 已关闭 / 单笔在飞），本次配置未写盘"
            );
            false
        }
    }
}

/// manifest 里 `mods.desk-pet.enabled` 是否为真（缺 id / 类型不对 → false）。
///
/// **S5 起这条判定的真正用途只剩单测与排障**：开窗决策改由 `ModRuntime::start`
/// 承担（宿主只在 `enabled` 为真时才创建并启动本 Mod）。路径参数已去掉——
/// 本 crate 不持 manifest。
pub fn manifest_enabled(manifest: &Value) -> bool {
    manifest
        .get("mods")
        .and_then(|mods| mods.get(DESK_PET_ID))
        .and_then(|entry| entry.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `mods.desk-pet.config` 那段对象（缺级 → `Null`，交给 `from_json` 全缺省）。
    fn closed_config(manifest: &Value) -> Value {
        manifest
            .get("mods")
            .and_then(|mods| mods.get(DESK_PET_ID))
            .and_then(|entry| entry.get("config"))
            .cloned()
            .unwrap_or(Value::Null)
    }

    #[test]
    fn config_falls_back_when_id_or_config_is_missing_or_wrong_typed() {
        for manifest in [
            json!({}),
            json!({"mods": {}}),
            json!({"mods": {"other": {"enabled": true, "config": {"hit": "through"}}}}),
            json!({"mods": {"desk-pet": {"enabled": true}}}),
            json!({"mods": {"desk-pet": {"config": null}}}),
            json!({"mods": {"desk-pet": {"config": [1, 2, 3]}}}),
            json!(null),
            json!([]),
        ] {
            assert_eq!(
                crate::DeskPetConfig::from_json(&closed_config(&manifest)),
                crate::DeskPetConfig::default(),
                "{manifest}"
            );
        }
    }

    #[test]
    fn config_parses_fields_with_contract_fallbacks() {
        let manifest = json!({"mods": {"desk-pet": {"config": {
            "hit": "through",
            "opacity": 0.5,
            "always_on_top": false,
            "height_ratio": 0.4,
        }}}});
        let config = crate::DeskPetConfig::from_json(&closed_config(&manifest));
        assert_eq!(config.hit, crate::config::HitMode::Through);
        assert_eq!(config.opacity, 0.5);
        assert!(!config.always_on_top);
        assert_eq!(config.height_ratio, 0.4);

        let bad = json!({"mods": {"desk-pet": {"config": {
            "hit": "click",
            "opacity": 9.0,
            "height_ratio": 0.01,
        }}}});
        let config = crate::DeskPetConfig::from_json(&closed_config(&bad));
        assert_eq!(config.hit, crate::config::HitMode::Opaque);
        assert_eq!(config.opacity, crate::config::OPACITY_MAX);
        assert_eq!(config.height_ratio, crate::config::HEIGHT_RATIO_MIN);
    }

    #[test]
    fn skin_key_reads_independently_of_the_four_config_keys() {
        let with_skin = json!({"hit": "through", "skin": "neko/runtime/neko.model3.json"});
        assert_eq!(
            skin_from_json(&with_skin),
            Some("neko/runtime/neko.model3.json".to_string())
        );
        for bad in [
            json!({}),
            json!({"skin": ""}),
            json!({"skin": 7}),
            json!(null),
        ] {
            assert_eq!(skin_from_json(&bad), None, "{bad}");
        }
    }

    #[test]
    fn manifest_enabled_reads_only_a_real_bool() {
        assert!(manifest_enabled(
            &json!({"mods": {"desk-pet": {"enabled": true}}})
        ));
        assert!(!manifest_enabled(
            &json!({"mods": {"desk-pet": {"enabled": false}}})
        ));
        assert!(!manifest_enabled(
            &json!({"mods": {"desk-pet": {"enabled": "true"}}})
        ));
        assert!(!manifest_enabled(
            &json!({"mods": {"other": {"enabled": true}}})
        ));
        assert!(!manifest_enabled(&json!({})));
    }

    /// 能力不可用 ⇒ 如实 `false`，**不**自行造一个写者（这是迁移前后最重要的
    /// 语义差别：宿主版在 `NotInstalled` 时会回退直写）。这条单测跑在没有注入
    /// `ModOwnConfig` 的上下文里。
    #[test]
    fn saving_without_the_own_config_capability_reports_false() {
        assert!(!save_config(&crate::DeskPetConfig::default()));
        assert!(!save_skin("bai/runtime/bai.model3.json"));
    }
}
