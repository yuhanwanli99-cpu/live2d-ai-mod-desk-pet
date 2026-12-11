//! 表情来源于当前模型声明的 exp3 文件。
use std::cell::RefCell;
use std::path::{Path, PathBuf};

#[derive(Default)]
struct State {
    model: Option<PathBuf>,
    options: Vec<(String, Vec<Parameter>)>,
    active: Option<usize>,
    applied: Vec<String>,
    changed: bool,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Parameter {
    id: String,
    value: f32,
    blend: Option<String>,
}

thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

pub(super) fn reset(model: &Path) {
    STATE.set(State {
        model: Some(model.to_path_buf()),
        ..Default::default()
    });
}

pub(super) fn items() -> (Option<usize>, Vec<String>) {
    STATE.with_borrow_mut(|state| {
        if let Some(model) = state.model.take() {
            state.options = read_catalog(&model);
        }
        (
            state.active,
            state.options.iter().map(|(name, _)| name.clone()).collect(),
        )
    })
}

fn read_catalog(model: &Path) -> Vec<(String, Vec<Parameter>)> {
    let Some(parent) = model.parent().and_then(|p| p.canonicalize().ok()) else {
        return Vec::new();
    };
    let Some(raw) = std::fs::read(model)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
    else {
        return Vec::new();
    };
    let Some(expressions) = raw
        .pointer("/FileReferences/Expressions")
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    expressions
        .iter()
        .filter_map(|entry| {
            let name = entry.get("Name")?.as_str()?;
            let file = parent
                .join(entry.get("File")?.as_str()?)
                .canonicalize()
                .ok()?;
            if !file.starts_with(&parent) || file.metadata().ok()?.len() > 256 * 1024 {
                return None;
            }
            let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
            let parameters: Vec<Parameter> =
                serde_json::from_value(raw.get("Parameters")?.clone()).ok()?;
            (!parameters.is_empty()).then(|| (name.to_owned(), parameters))
        })
        .collect()
}

pub(super) fn select(index: Option<usize>) {
    STATE.with_borrow_mut(|state| {
        state.active = index.filter(|&i| i < state.options.len());
        state.changed = true;
    });
}

pub(super) fn apply(model: &mut l2d::renderer::ModelRendererCore, speaking: bool) {
    STATE.with_borrow_mut(|state| {
        if speaking {
            if !state.applied.is_empty() {
                state.changed = true;
            }
        } else if !state.changed {
            return;
        }
        for id in state.applied.drain(..) {
            model.clear_override_parameter(&id);
        }
        if !speaking {
            state.changed = false;
            let Some(index) = state.active else { return };
            for parameter in &state.options[index].1 {
                let Some(old) = model.stack().get_parameter(&parameter.id) else {
                    continue;
                };
                let value = match parameter.blend.as_deref() {
                    Some("Multiply") => old * parameter.value,
                    Some("Overwrite") => parameter.value,
                    _ => old + parameter.value,
                };
                if model.override_parameter(&parameter.id, value) {
                    state.applied.push(parameter.id.clone());
                }
            }
        }
    });
}
