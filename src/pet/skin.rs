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

use l2d::asset::ModelPackage;
use l2d::model::LoadedModel;
use l2d::renderer::{OffscreenRenderer, RgbaFrame};
use live2d_ai_mod_system::ModelCatalog;

use super::window_state::Generation;

static LOADED_ONCE: AtomicBool = AtomicBool::new(false);
static SWITCH: Mutex<Switch> = Mutex::new(Switch {
    serial: 0,
    waiting: None,
    result: None,
    save: None,
    placement: None,
    working: false,
    issue: None,
    recent: Vec::new(),
});

struct Request {
    generation: Generation,
    serial: u64,
    rel: String,
    path: Result<PathBuf, String>,
    save: bool,
}

struct Switch {
    serial: u64,
    waiting: Option<Request>,
    result: Option<(Request, Result<LoadedModel, String>)>,
    save: Option<(u64, String)>,
    placement: Option<serde_json::Value>,
    working: bool,
    issue: Option<String>,
    recent: Vec<String>,
}

fn with_switch<T>(f: impl FnOnce(&mut Switch) -> T) -> T {
    f(&mut SWITCH.lock().unwrap_or_else(|e| e.into_inner()))
}

/// 宿主模型目录快照；能力不可用 → `None`（调用方必须如实降级）。
fn catalog() -> Option<ModelCatalog> {
    super::caps::get().catalog.catalog()
}

/// 用户保存的皮肤相对路径。
pub fn current() -> Option<String> {
    super::state::skin()
}

/// 先准备最新请求；窗口线程呈现首帧之前，现有选择与配置保持原样。
pub fn select(rel: &str) {
    schedule(rel, true, None);
}

pub fn reload(path: &std::path::Path) {
    schedule("", false, Some(path.to_path_buf()));
}

fn schedule(rel: &str, save: bool, reload: Option<PathBuf>) {
    let generation = super::runtime::generation();
    let path = reload.map(Ok).unwrap_or_else(|| {
        catalog()
            .filter(|c| c.builtin_rel_path == rel || c.entries.iter().any(|e| e.rel_path == rel))
            .map(|c| c.root.join(rel))
            .ok_or_else(|| "模型不在宿主目录列表中".to_string())
    });
    with_switch(|state| {
        state.serial += 1;
        state.issue = None;
        state.result = None;
        state.waiting = Some(Request {
            generation,
            serial: state.serial,
            rel: rel.to_owned(),
            path,
            save,
        });
        start_worker(state);
    });
}

fn start_worker(state: &mut Switch) {
    if state.working {
        return;
    }
    state.working = true;
    if let Err(err) = std::thread::Builder::new()
        .name("desk-pet-skin".into())
        .spawn(worker)
    {
        state.working = false;
        state.waiting = None;
        state.save = None;
        state.issue = Some(format!("换肤后台线程启动失败：{err}"));
    }
}

enum Job {
    Save(u64, String),
    Load(Request),
    Placement(serde_json::Value),
}

fn worker() {
    while let Some(job) = with_switch(|state| {
        if let Some((id, rel)) = state.save.take() {
            return Some(Job::Save(id, rel));
        }
        if let Some(request) = state.waiting.take() {
            return Some(Job::Load(request));
        }
        if let Some(patch) = state.placement.take() {
            return Some(Job::Placement(patch));
        }
        state.working = false;
        None
    }) {
        match job {
            Job::Save(serial, rel) => {
                if !super::manifest::save_skin(&rel) {
                    let message = "本次已换肤，保存失败，重启后仍用上次保存的模型";
                    tracing::warn!(target: "desk_pet", skin = %rel, "{message}");
                    with_switch(|state| {
                        if state.serial == serial {
                            state.issue = Some(message.to_owned());
                        }
                    });
                }
            }
            Job::Placement(patch) => {
                if !super::manifest::submit(patch) {
                    tracing::warn!(target: "desk_pet", "角色窗口位置未保存");
                }
            }
            Job::Load(request) => {
                let result = request
                    .path
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|path| prepare(path));
                with_switch(|state| {
                    if state.serial == request.serial && super::runtime::accepts(request.generation)
                    {
                        state.result = Some((request, result));
                    }
                });
            }
        }
    }
}

#[cfg(windows)]
pub(super) fn save_placement(placement: super::window::geometry::Placement) {
    with_switch(|state| {
        state.placement = Some(serde_json::json!({ "placement": placement }));
        start_worker(state);
    });
}

pub(super) fn issue() -> Option<String> {
    with_switch(|state| state.issue.clone())
}

fn prepare(path: &std::path::Path) -> Result<LoadedModel, String> {
    let package = ModelPackage::load(path)
        .map_err(|err| format!("加载皮套包失败（{}）：{err}", path.display()))?;
    // 按纹理尺寸估算换肤期间额外的解码与上传空间。旧模型会一直留到首帧通过。
    let estimated = package.texture_bytes().iter().try_fold(
        package.moc3_bytes().len() as u64,
        |total, texture| {
            let header = texture.get(0..24)?;
            if !header.starts_with(b"\x89PNG\r\n\x1a\n") || &header[12..16] != b"IHDR" {
                return None;
            }
            let width = u64::from(u32::from_be_bytes(header[16..20].try_into().ok()?));
            let height = u64::from(u32::from_be_bytes(header[20..24].try_into().ok()?));
            total
                .checked_add(width.checked_mul(height)?.checked_mul(8)?)?
                .checked_add(texture.len() as u64)
        },
    );
    if !estimated.is_some_and(|bytes| bytes <= 512 * 1024 * 1024) {
        return Err("贴图格式不可识别或换肤暂存空间超过 512 MiB".to_owned());
    }
    LoadedModel::resolve(package).map_err(|err| format!("解析皮套失败：{err}"))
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
    let recent = with_switch(|state| state.recent.clone());
    out.sort_by_key(|(_, rel)| recent.iter().position(|r| r == rel).unwrap_or(usize::MAX));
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

/// 尝试提交候选模型的首帧。失败时原渲染核心始终可继续使用。
pub fn apply_pending(
    renderer: &mut OffscreenRenderer,
    present: impl FnOnce(&mut RgbaFrame) -> Result<(), String>,
) -> Option<PathBuf> {
    let (request, result) = with_switch(|state| state.result.take())?;
    if !super::runtime::accepts(request.generation) {
        return None;
    }
    let first = result.and_then(|loaded| {
        let mut fresh = renderer
            .core()
            .load_fresh(&loaded)
            .map_err(|err| format!("装载皮套失败：{err}"))?;
        std::mem::swap(renderer.core(), &mut fresh);
        let result = super::bridge::update_renderer(renderer)
            .and_then(|()| renderer.render_frame())
            .map_err(|err| format!("换肤首帧失败：{err}"))
            .and_then(|mut frame| present(&mut frame));
        if result.is_err() {
            std::mem::swap(renderer.core(), &mut fresh);
        }
        result
    });
    match first {
        Ok(()) => {
            let path = request.path.ok();
            if !request.save {
                return path;
            }
            super::state::set_skin(&request.rel);
            with_switch(|state| {
                state.recent.retain(|rel| rel != &request.rel);
                state.recent.insert(0, request.rel.clone());
                state.recent.truncate(8);
                state.save = Some((request.serial, request.rel));
                start_worker(state);
            });
            path
        }
        Err(err) => {
            tracing::warn!(target: "desk_pet", skin = %request.rel, "换肤失败，保留旧皮套：{err}");
            with_switch(|state| state.issue = Some(err));
            None
        }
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
