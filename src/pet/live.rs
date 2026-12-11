//! 宠物窗运行中可改的配置（右键菜单写、帧循环读）。
//!
//! 只放透明度、置顶和原来的命中/窗高。改完记进 `mods.json` 的
//! `mods.desk-pet.config`，下次开窗还在。整窗穿透不放进菜单：打开之后
//! 右键点不到角色，只能靠网页上的按钮回来。
//!
//! **S2 迁移差异**：原宿主用 `desk_pet/config.rs` 的 `DeskPetConfig`，本 crate 用
//! `crate::config::DeskPetConfig`——同一张表（四键 / 同缺省 / 同边界），不再有
//! 第二个配置类型。

use std::sync::Mutex;

use crate::config::{
    ALWAYS_ON_TOP_DEFAULT, DeskPetConfig, HEIGHT_RATIO_DEFAULT, HIT_DEFAULT, OPACITY_DEFAULT,
    OPACITY_MAX, OPACITY_MIN,
};

static LIVE: Mutex<DeskPetConfig> = Mutex::new(DeskPetConfig {
    hit: HIT_DEFAULT,
    opacity: OPACITY_DEFAULT,
    always_on_top: ALWAYS_ON_TOP_DEFAULT,
    height_ratio: HEIGHT_RATIO_DEFAULT,
});

fn with_live<R>(f: impl FnOnce(&mut DeskPetConfig) -> R) -> R {
    match LIVE.lock() {
        Ok(mut guard) => f(&mut guard),
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

pub fn publish(config: DeskPetConfig) {
    with_live(|slot| *slot = config);
}

pub fn get() -> DeskPetConfig {
    with_live(|slot| *slot)
}

pub fn opacity() -> f32 {
    get().opacity
}

/// 透明度加减一档（0.1）。已经到头就停在边界。
/// 2026-11-17 纠正版菜单**不再**提供「淡一点 / 浓一点」，这个函数只为
/// 配置层的边界语义与单测留着，不在产品路径上被调用。
#[cfg_attr(not(test), allow(dead_code))]
pub fn nudge_opacity(delta: f32) -> DeskPetConfig {
    with_live(|slot| {
        let next = (slot.opacity + delta).clamp(OPACITY_MIN, OPACITY_MAX);
        // 浮点台阶对齐到 0.1，避免 0.30000004 写进配置。
        slot.opacity = (next * 10.0).round() / 10.0;
        slot.opacity = slot.opacity.clamp(OPACITY_MIN, OPACITY_MAX);
        *slot
    })
}

pub fn set_opacity(value: f32) -> DeskPetConfig {
    with_live(|slot| {
        slot.opacity = value.clamp(OPACITY_MIN, OPACITY_MAX);
        *slot
    })
}

pub fn set_always_on_top(on: bool) -> DeskPetConfig {
    with_live(|slot| {
        slot.always_on_top = on;
        *slot
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_steps_stay_inside_the_contract() {
        publish(DeskPetConfig {
            opacity: 1.0,
            ..DeskPetConfig::default()
        });
        assert!((nudge_opacity(-0.1).opacity - 0.9).abs() < 0.001);
        publish(DeskPetConfig {
            opacity: OPACITY_MIN,
            ..DeskPetConfig::default()
        });
        assert_eq!(nudge_opacity(-0.1).opacity, OPACITY_MIN);
        publish(DeskPetConfig {
            opacity: 0.95,
            ..DeskPetConfig::default()
        });
        let topped = nudge_opacity(0.1).opacity;
        assert!(topped <= OPACITY_MAX);
    }
}
