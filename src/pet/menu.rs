//! 桌宠窗右键菜单（2026-11-17 纠正版）：**六组**，子菜单用 `MF_POPUP`。
//!
//! - 只在新版 `hit.rs` 判定的「角色 / 气泡像素」上弹；空像素不弹、照旧穿透。
//! - `TPM_RETURNCMD` 同步拿命令号，**不发 `WM_COMMAND`**，`wnd_proc` 与
//!   `window.rs` 一行都不用改。菜单是模态的，调用方必须先松开 `STATE` 锁。
//! - 这次右键既不进 `start_drag` 也不进 `talk::on_down/...`：不拖拽、不录音。
//! - 命令表、打勾规则在平台无关的 `menu_state.rs`；这里只建 Win32 菜单、
//!   做副作用（置顶 / 皮肤 / 关窗 / 会话框），并写该写的两处持久化。
//!
//! 刻意**不做**：退出进程、透明度加减、打开 `/app/` 但把宠物留在桌面、
//! 第二套设置页。`live.rs` 里的透明度仍在配置里，只是不再由菜单改。

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::chat::{self, FlushError};
use super::live;
use super::menu_state::{self, Command, Group};
use super::mode::{Mode, apply};
use super::skin;
use super::win32::*;

enum Handoff {
    Saving(mpsc::Receiver<Result<(), String>>),
    Opening(Instant),
}

thread_local! {
    static HANDOFF: RefCell<Option<Handoff>> = const { RefCell::new(None) };
}

pub(super) fn handoff_pending() -> bool {
    HANDOFF.with_borrow(Option::is_some)
}

fn handoff_error(hwnd: Hwnd, reason: &str) {
    tracing::warn!(target: "desk_pet", "{reason}");
    unsafe {
        MessageBoxW(
            hwnd,
            wide(reason).as_ptr(),
            wide("切换到主窗口").as_ptr(),
            0x30,
        )
    };
}

pub(super) fn finish_draft_handoff(
    flush: impl FnOnce() -> Result<(), FlushError>,
    open_main: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    flush().map_err(|error| match error {
        FlushError::Conflict => "主窗口的草稿已改变。请核对另一端的草稿后再重试切换。".to_owned(),
        FlushError::Failed => {
            "无法确认草稿已保存。请检查宿主连接后重试，或先复制保存草稿。".to_owned()
        }
    })?;
    open_main()
}

fn begin_handoff(hwnd: Hwnd) {
    if handoff_pending() {
        return;
    }
    if let Some(reason) = chat::handoff_blocker() {
        handoff_error(hwnd, reason);
        return;
    }
    chat::retain_draft();
    chat::enable_chat(false);
    let generation = super::runtime::generation();
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::Builder::new()
        .name("desk-pet-main-window".into())
        .spawn(move || {
            let result = finish_draft_handoff(chat::flush_draft, || {
                if !super::runtime::accepts(generation) {
                    return Ok(());
                }
                apply(Mode::Web).reason.map_or(Ok(()), Err)
            });
            let _ = tx.send(result);
        });
    if worker.is_ok() {
        HANDOFF.with_borrow_mut(|pending| *pending = Some(Handoff::Saving(rx)));
    } else {
        chat::enable_chat(true);
        handoff_error(hwnd, "无法启动草稿交接，请重试。");
    }
}

pub(super) fn poll_handoff(hwnd: Hwnd) {
    let failure = HANDOFF.with_borrow_mut(|pending| {
        let failure = match pending.as_ref()? {
            Handoff::Saving(reply) => match reply.try_recv() {
                Ok(Ok(())) => {
                    // 宿主接受打开请求后，启动器仍需接管并关闭桌宠。
                    *pending = Some(Handoff::Opening(Instant::now() + Duration::from_secs(15)));
                    return None;
                }
                Ok(Err(reason)) => reason,
                Err(mpsc::TryRecvError::Empty) => return None,
                Err(mpsc::TryRecvError::Disconnected) => "草稿交接中断，请重试。".into(),
            },
            Handoff::Opening(deadline) if Instant::now() < *deadline => return None,
            Handoff::Opening(_) => "桌宠仍在运行，请检查主窗口是否已打开，然后重试。".into(),
        };
        pending.take();
        Some(failure)
    });
    if let Some(reason) = failure {
        chat::enable_chat(true);
        handoff_error(hwnd, &reason);
    }
}

/// 置顶与当前皮肤之外的一切都只住内存：这里只写 `mods.desk-pet.config`。
/// M1R2：保存被拒（writer 队列满/关闭）必须**如实上报**——静默当成功
/// 会让 UI 显示与磁盘脱节。
fn remember(config: crate::config::DeskPetConfig) {
    live::publish(config);
    if !super::manifest::save_config(&config) {
        tracing::warn!(target: "desk_pet", "菜单配置保存被拒（own-config writer 队列满/关闭），本次修改未落盘");
    }
}

fn apply_topmost(hwnd: Hwnd, on: bool) {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            after,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// 子菜单由父菜单接管，父 `DestroyMenu` 会递归销毁；空皮肤表退化成一个组头。
unsafe fn append_group(menu: Hmenu, group: &Group, labels: &mut Vec<Vec<u16>>) {
    let head = wide(&group.label);
    if group.children.is_empty() {
        let mut flags = MF_STRING;
        if group.checked {
            flags |= MF_CHECKED;
        }
        let id = group.command.unwrap_or(0);
        if id == 0 {
            flags |= MF_GRAYED;
        }
        unsafe { AppendMenuW(menu, flags, id, head.as_ptr()) };
        labels.push(head);
        return;
    }
    let sub = unsafe { CreatePopupMenu() };
    if sub.is_null() {
        return;
    }
    for child in &group.children {
        let mut flags = MF_STRING;
        if child.checked {
            flags |= MF_CHECKED;
        }
        if !child.enabled {
            flags |= MF_GRAYED | MF_DISABLED;
        }
        let text = wide(&child.label);
        unsafe { AppendMenuW(sub, flags, child.id, text.as_ptr()) };
        labels.push(text);
    }
    unsafe { AppendMenuW(menu, MF_POPUP, sub as usize, head.as_ptr()) };
    labels.push(head);
}

/// 副作用分类（纯函数，单测钉住「哪些动作会写盘 / 关窗」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Effect {
    None,
    Topmost,
    BackToWeb,
    Skin(usize),
    Voice,
    Chat,
    HidePet,
    Reveal,
    Recenter,
    Scale(u8),
    Opacity(u8),
    Search,
    Expression(Option<usize>),
    Hit(crate::config::HitMode),
    ClearHistory,
    Exit,
}

#[must_use]
fn effect_of(command: &Command) -> Effect {
    match command {
        Command::TopmostToggle => Effect::Topmost,
        Command::BackToWeb => Effect::BackToWeb,
        Command::Skin(i) => Effect::Skin(*i),
        Command::Voice(_) => Effect::Voice,
        Command::ChatToggle | Command::ChatTopmost(_) => Effect::Chat,
        Command::HidePet => Effect::HidePet,
        Command::Reveal => Effect::Reveal,
        Command::Recenter => Effect::Recenter,
        Command::Scale(value) => Effect::Scale(*value),
        Command::Opacity(value) => Effect::Opacity(*value),
        Command::Search => Effect::Search,
        Command::Expression(index) => Effect::Expression(*index),
        Command::Hit(mode) => Effect::Hit(*mode),
        Command::Exit => Effect::Exit,
        Command::ClearHistory => Effect::ClearHistory,
        Command::DialogToggle
        | Command::UserToggle
        | Command::AiToggle
        | Command::Gaze
        | Command::Snap => Effect::None,
    }
}

fn dispatch(hwnd: Hwnd, command: Command, skins: &[(String, String)]) {
    if handoff_pending() && matches!(command, Command::ChatToggle) {
        return;
    }
    menu_state::apply(&command);
    match effect_of(&command) {
        Effect::None => {}
        Effect::Voice => {
            tracing::info!(
                target: "desk_pet",
                mode = ?menu_state::get().voice,
                "语音输入档位（没配钥匙时只选档，不打上游）"
            );
        }
        Effect::Chat => {
            // 下一帧 companion.tick 里的 chat::poll() 会按状态开/关/置顶。
            tracing::info!(target: "desk_pet", "简易会话框状态已更新");
        }
        Effect::Topmost => {
            let next = !live::get().always_on_top;
            apply_topmost(hwnd, next);
            remember(live::set_always_on_top(next));
            tracing::info!(target: "desk_pet", on = next, "右键「置顶 / 取消置顶」");
        }
        Effect::BackToWeb => begin_handoff(hwnd),
        Effect::Reveal => unsafe {
            SendMessageW(hwnd, WM_REVEAL_PET, 0, 0);
        },
        Effect::Recenter => {
            super::window::geometry::request(super::window::geometry::Request::Recenter)
        }
        Effect::Scale(value) => {
            super::window::geometry::request(super::window::geometry::Request::Preset(value))
        }
        Effect::Opacity(value) => {
            let opacity = if value == 0 {
                crate::config::OPACITY_DEFAULT
            } else {
                f32::from(value) / 100.
            };
            remember(live::set_opacity(opacity));
        }
        Effect::Search => super::model_picker::open(hwnd, skins),
        Effect::Expression(index) => super::expression::select(index),
        Effect::HidePet => unsafe {
            ShowWindow(hwnd, SW_HIDE);
        },
        Effect::Hit(mode) => super::hit::set_mode(hwnd, mode),
        Effect::ClearHistory => super::chat::clear(),
        Effect::Exit => unsafe {
            PostMessageW(hwnd, WM_CLOSE, 0, 0);
        },
        Effect::Skin(index) => {
            if let Some((name, rel)) = skins.get(index) {
                skin::select(rel);
                tracing::info!(target: "desk_pet", skin = %name, "右键「切换皮肤」");
            } else {
                tracing::warn!(target: "desk_pet", index, "皮肤索引越界，忽略");
            }
        }
    }
}

/// `on_pet` = 右键点是否落在角色或气泡像素上（由 `hit.rs` 判定）。
pub fn show(hwnd: Hwnd, cx: i32, cy: i32, on_pet: bool) -> Lresult {
    if !on_pet {
        return 0;
    }
    let mut at = Point { x: cx, y: cy };
    if unsafe { ClientToScreen(hwnd, &mut at) } == 0 {
        return 0;
    }
    show_at(hwnd, at)
}

pub(super) fn show_at(hwnd: Hwnd, at: Point) -> Lresult {
    let state = menu_state::get();
    let topmost = live::get().always_on_top;
    let skins = skin::installed();
    let names: Vec<String> = skins.iter().map(|(name, _)| name.clone()).collect();
    let mut groups = menu_state::build(&state, topmost, &names, skin::active_index(&skins));
    if let Some(issue) = skin::issue() {
        groups.push(Group {
            label: issue,
            command: Some(0),
            checked: false,
            children: Vec::new(),
        });
    }
    groups[3].children.push(menu_state::Entry {
        label: "清除对话历史".into(),
        checked: false,
        id: menu_state::ID_CLEAR_HISTORY,
        enabled: true,
    });
    let expression = super::expression::items();
    let skin_group = &mut groups[2].children;
    skin_group.push(menu_state::Entry {
        label: "恢复自动表情".into(),
        id: menu_state::ID_AUTO_EXPRESSION,
        checked: expression.0.is_none(),
        enabled: !expression.1.is_empty(),
    });
    for (index, name) in expression.1.into_iter().enumerate() {
        skin_group.push(menu_state::Entry {
            label: name,
            id: menu_state::ID_EXPRESSION + index,
            checked: expression.0 == Some(index),
            enabled: true,
        });
    }
    let active = super::hit::mode();
    for entry in groups.iter_mut().flat_map(|group| &mut group.children) {
        if let Some(Command::Hit(mode)) = Command::from_id(entry.id) {
            entry.checked = mode == active;
        }
    }
    // SAFETY: 菜单句柄由本函数创建，父菜单最后按一次 DestroyMenu 递归销毁；
    // `labels` 里所有宽字符串在整个菜单构建期间存活；`at` 是栈上 POINT。
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return 0;
        }
        let mut labels: Vec<Vec<u16>> = Vec::new();
        for group in &groups {
            append_group(menu, group, &mut labels);
        }
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD,
            at.x,
            at.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        DestroyMenu(menu);
        // MSDN：NOACTIVATE 窗在菜单关闭后补一条空消息。
        PostMessageW(hwnd, WM_NULL, 0, 0);
        if let Some(command) = Command::from_id(cmd as usize) {
            dispatch(hwnd, command, &skins);
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::menu_state::VoiceMode;
    use super::*;

    #[test]
    fn only_topmost_and_skin_have_persistent_side_effects() {
        assert_eq!(effect_of(&Command::TopmostToggle), Effect::Topmost);
        assert_eq!(effect_of(&Command::Skin(2)), Effect::Skin(2));
        assert_eq!(effect_of(&Command::BackToWeb), Effect::BackToWeb);
        assert_eq!(effect_of(&Command::Voice(VoiceMode::Off)), Effect::Voice);
        assert_eq!(effect_of(&Command::ChatToggle), Effect::Chat);
        assert_eq!(effect_of(&Command::DialogToggle), Effect::None);
        assert_eq!(effect_of(&Command::UserToggle), Effect::None);
        assert_eq!(effect_of(&Command::AiToggle), Effect::None);
    }

    #[test]
    fn menu_groups_and_their_submenu_item_counts() {
        let skins = [("bai".to_string(), "bai/runtime/bai.model3.json".to_string())];
        let names: Vec<String> = skins.iter().map(|(n, _)| n.clone()).collect();
        let groups = menu_state::build(&menu_state::MenuState::default(), true, &names, 0);
        let item_counts: Vec<_> = groups.iter().map(|group| group.children.len()).collect();
        assert_eq!(item_counts, [9, 9, 2, 8, 0, 0]);
        assert_eq!(groups[4].command, Some(menu_state::ID_BACK_TO_WEB));
        assert_eq!(groups[5].command, Some(menu_state::ID_EXIT));
    }
}
