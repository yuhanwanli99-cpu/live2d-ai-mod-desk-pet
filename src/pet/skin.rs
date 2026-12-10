//! 「切换皮肤」：列出已安装模型、记住当前皮肤、把换肤请求交给帧循环。
//!
//! # 迁移差异（S4）
//!
//! 宿主时代本模块直接调 `crate::web_api::model_root::model_root()` 与
//! `std::fs::read_dir` 自己扫目录。搬进 Mod 后改用宿主能力
//! [`live2d_ai_mod_system::ModModelCatalog`]：
//!
//! - **唯一模型根**仍由宿主裁决（`ModelCatalog::root`），本 crate 不建第二根；
//! - 扫描结果由宿主给出（`ModelCatalog::entries`），本 crate 不再自己 read_dir；
//! - 出厂兜底的相对路径由宿主给出（`ModelCatalog::builtin_rel_path`）。
//!
//! 能力不可用时**如实降级**：`model_path()` 返回 `None`（窗不开），`installed()`
//! 返回空表（菜单那一组只有组头）——不猜路径、不假装有皮套。
//!
//! 皮肤是相对模型根的 `*.model3.json` 路径（如 `bai/runtime/bai.model3.json`），
//! 持久在 `mods.desk-pet.config.skin`，**不塞进 `DeskPetConfig`**（它是 `Copy`，
//! 塞 String 会连带破坏配置层与全部单测）。

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use live2d_ai_mod_system::ModelCatalog;

static PENDING: Mutex<Option<String>> = Mutex::new(None);
/// 帧循环是否已经按当前皮肤装载过一次（首帧给个信息日志，不重复刷）。
static LOADED_ONCE: AtomicBool = AtomicBool::new(false);

fn with_pending<R>(f: impl FnOnce(&mut Option<String>) -> R) -> R {
    match PENDING.lock() {
        Ok(mut guard) => f(&mut guard),
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

/// 宿主模型目录快照；能力不可用 → `None`（调用方必须如实降级）。
fn catalog() -> Option<ModelCatalog> {
    super::caps::get().catalog.catalog()
}

/// 用户保存的皮肤相对路径。
pub fn current() -> Option<String> {
    super::state::skin()
}

/// 菜单选中一项：只写内存 + 交给宿主 writer 落盘，不碰别的键。
/// 保存被拒必须如实上报（同 `menu::remember`）。
pub fn select(rel: &str) {
    super::state::set_skin(rel);
    with_pending(|slot| *slot = Some(rel.to_string()));
    if !super::manifest::save_skin(rel) {
        tracing::warn!(
            target: "desk_pet",
            "换肤保存被拒（own-config 能力不可用 / 队列满 / 已关闭），本次皮肤未落盘"
        );
    }
}

/// 帧循环取一次待换皮肤（取走即清）。
pub fn take() -> Option<String> {
    with_pending(Option::take)
}

/// 这次开窗要加载的 `model3.json` 绝对路径（含出厂兜底）。
///
/// `None` = 模型目录能力不可用——**窗不该开**（调用方如实报错，不猜路径）。
pub fn model_path() -> Option<PathBuf> {
    let catalog = catalog()?;
    if let Some(rel) = current() {
        return Some(catalog.root.join(rel));
    }
    let builtin = catalog.root.join(&catalog.builtin_rel_path);
    if builtin.is_file() {
        return Some(builtin);
    }
    // 无皮套发行版的首个模型来自用户导入的模型库。
    catalog
        .entries
        .iter()
        .filter(|entry| catalog.root.join(&entry.rel_path).is_file())
        .min_by(|left, right| left.rel_path.cmp(&right.rel_path))
        .map(|entry| catalog.root.join(&entry.rel_path))
        .or(Some(builtin))
}

/// 模型 id（一级目录名），给菜单当显示名。
fn display_name(rel: &str) -> String {
    std::path::Path::new(rel)
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::path::Path::new(rel)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("模型")
                .to_string()
        })
}

/// 菜单里可选的皮套表 `(显示名, 相对路径)`。
///
/// 能力不可用 → 空表（菜单那一组只有组头）；**不**谎称有一个出厂项——
/// 没有目录就没有可加载的皮套，报一项出来只会在选中时失败。
#[must_use]
pub fn installed() -> Vec<(String, String)> {
    let Some(catalog) = catalog() else {
        return Vec::new();
    };
    let mut out: Vec<(String, String)> = catalog
        .entries
        .iter()
        .map(|entry| (display_name(&entry.rel_path), entry.rel_path.clone()))
        .collect();
    out.sort_by(|a, b| a.1.cmp(&b.1));
    let builtin = catalog.builtin_rel_path.as_str();
    if !out.iter().any(|(_, rel)| rel == builtin) && catalog.root.join(builtin).is_file() {
        out.push((display_name(builtin), builtin.to_string()));
        out.sort_by(|a, b| a.1.cmp(&b.1));
    }
    out
}

/// 菜单里该给哪一项打勾。找不到就落回出厂项，再退回第一项。
#[must_use]
pub fn active_index(list: &[(String, String)]) -> usize {
    if let Some(cur) = current() {
        return list.iter().position(|(_, rel)| rel == &cur).unwrap_or(0);
    }
    let builtin = catalog().map(|c| c.builtin_rel_path).unwrap_or_default();
    list.iter()
        .position(|(_, rel)| rel == &builtin)
        .unwrap_or(0)
}

/// 帧循环每帧调，真正换掉离屏渲染器里的那一套皮套。
/// 失败只记日志（旧模型继续跑），**不向调用方返回 Err**。
///
/// **跨平台**（S-Linux）：只操作 `l2d` 的 renderer 与 `ModModelCatalog`，
/// 没有 Win32 依赖。原先的门禁去掉后两平台共用同一份换肤实现。
pub fn apply_pending(renderer: &mut l2d::renderer::OffscreenRenderer) {
    let Some(rel) = take() else {
        return;
    };
    let Some(root) = catalog().map(|c| c.root) else {
        tracing::error!(target: "desk_pet", skin = %rel, "模型目录能力不可用，换肤跳过");
        return;
    };
    let path = root.join(&rel);
    let result = (|| -> Result<(), String> {
        let package = l2d::asset::ModelPackage::load(&path)
            .map_err(|e| format!("加载皮套包失败（{}）: {e}", path.display()))?;
        let loaded =
            l2d::model::LoadedModel::resolve(package).map_err(|e| format!("解析皮套失败: {e}"))?;
        // load_fresh：先在旁支建好整套栈，成功才原子替换，避免上游原地换
        // 失败留下的半状态（0.3.5 热换 panic 的修法 B）。
        let fresh = renderer
            .core()
            .load_fresh(&loaded)
            .map_err(|e| format!("装载皮套失败: {e}"))?;
        *renderer.core() = fresh;
        Ok(())
    })();
    match result {
        Ok(()) => tracing::info!(target: "desk_pet", skin = %rel, "皮肤已切换"),
        Err(e) => tracing::error!(target: "desk_pet", skin = %rel, "换肤失败，保留旧皮套：{e}"),
    }
}

/// 首帧装载完成后调一次（只为日志与排障，不是状态）。
pub fn mark_loaded_once() -> bool {
    !LOADED_ONCE.swap(true, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 能力不可用时不 panic、不猜路径——如实给空表 / None。
    #[test]
    fn without_the_catalog_capability_everything_degrades_to_none() {
        assert!(installed().is_empty(), "没有目录能力就没有可选项");
        assert!(model_path().is_none(), "没有目录能力就不该开窗");
        assert_eq!(active_index(&[]), 0, "空表时下标退回 0，不 panic");
    }

    #[test]
    fn relative_paths_are_forward_slash_and_unique() {
        let list = installed();
        let mut seen = std::collections::BTreeSet::new();
        for (_, rel) in list {
            assert!(!rel.contains('\\'), "{rel} 必须是正斜杠");
            assert!(seen.insert(rel));
        }
    }
}
