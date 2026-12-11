//! 有界会话历史与原生文本差量更新。
use super::window::current_edit;
use super::*;
use crate::pet::chat_history::History;

static HISTORY: Mutex<History> = Mutex::new(History::new());

fn with_history<R>(f: impl FnOnce(&mut History) -> R) -> R {
    match HISTORY.lock() {
        Ok(mut guard) => f(&mut guard),
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

/// 追加完整一句；只有很大的安全上限防无界，气泡省略策略不参与。
pub fn push(who: &'static str, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    with_history(|history| history.push(who, text));
    if who == "AI" {
        with_native(|n| n.waiting = false);
    }
    DIRTY.store(true, Ordering::SeqCst);
    super::disk::save();
}

pub(super) fn restore(lines: Vec<(String, String)>) {
    with_history(|history| {
        for (who, text) in lines {
            match who.as_str() {
                "我" => history.push("我", &text),
                "AI" => history.push("AI", &text),
                _ => {}
            }
        }
    });
    DIRTY.store(true, Ordering::SeqCst);
}

pub(super) fn snapshot() -> Vec<(String, String)> {
    with_history(|h| h.saved())
}

pub fn clear() {
    with_history(History::clear);
    DIRTY.store(true, Ordering::SeqCst);
    super::disk::clear();
}

pub fn progress(message: u64, revision: u64, ended: bool, text: &str) {
    if with_history(|history| history.reply_progress(message, revision, ended, text)) {
        with_native(|n| n.waiting = false);
        DIRTY.store(true, Ordering::SeqCst);
        if ended {
            super::disk::save();
        }
    }
}

const EM_GETSEL: u32 = 0x00b0;
const EM_REPLACESEL: u32 = 0x00c2;
const EM_SETREADONLY: u32 = 0x00cf;
const EM_GETFIRSTVISIBLELINE: u32 = 0x00ce;
const EM_LINESCROLL: u32 = 0x00b6;

fn view_line(edit: Hwnd) -> isize {
    unsafe { SendMessageW(edit, EM_GETFIRSTVISIBLELINE, 0, 0) }
}

fn near_bottom(edit: Hwnd) -> bool {
    let mut info = ScrollInfo {
        size: std::mem::size_of::<ScrollInfo>() as u32,
        mask: 7,
        ..Default::default()
    };
    if unsafe { GetScrollInfo(edit, 1, &mut info) } == 0 {
        return true;
    }
    info.position >= info.max - info.page.saturating_sub(1) as i32 - 1
}

pub(super) fn mark_seen() {
    if !with_native(|n| n.unseen) {
        return;
    }
    if let Some(edit) = current_edit()
        && near_bottom(edit)
    {
        title(false);
    }
}

fn title(unseen: bool) {
    with_native(|native| native.unseen = unseen);
}

pub(super) fn refresh_title() {
    let playing = crate::pet::bridge::is_playing();
    let activity = if playing {
        Some("正在播报")
    } else {
        crate::pet::talk::activity()
    };
    let update = with_native(|n| {
        let window = n.chat?;
        let status = activity.or(if n.retry.is_some() {
            Some("发送失败")
        } else if n.waiting {
            Some("等待回复")
        } else {
            None
        });
        let mut text = "桌宠对话".to_string();
        if let Some(status) = status {
            text.push_str(" · ");
            text.push_str(status);
        }
        if n.unseen {
            text.push_str(" · 有新消息");
        }
        if text == n.title {
            return None;
        }
        n.title = text.clone();
        Some((hwnd(window), text))
    });
    if let Some((window, text)) = update {
        unsafe { SetWindowTextW(window, wide(&text).as_ptr()) };
    }
}

fn replacement(old: &[u16], new: &[u16]) -> (usize, usize, usize) {
    let mut prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    if prefix > 0 && matches!(old.get(prefix - 1), Some(0xd800..=0xdbff)) {
        prefix -= 1;
    }
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (prefix, old.len() - suffix, new.len() - suffix)
}

fn move_offset(offset: usize, start: usize, old_end: usize, new_end: usize) -> usize {
    if offset <= start {
        offset
    } else if offset >= old_end {
        new_end + offset - old_end
    } else {
        offset.min(new_end)
    }
}

pub(super) fn update_text() {
    let Some(edit) = current_edit() else { return };
    let mut items = with_history(|history| {
        history
            .items()
            .map(|(id, text)| {
                let text = text
                    .replace("\r\n", "\n")
                    .replace('\r', "\n")
                    .replace('\n', "\r\n");
                (id, text.encode_utf16().collect::<Vec<_>>())
            })
            .collect::<Vec<_>>()
    });
    if items.is_empty() {
        items.push((0, "（还没有对话）".encode_utf16().collect()));
    }
    let old_items = with_native(|native| std::mem::replace(&mut native.shown, items.clone()));
    let dropped = items
        .first()
        .and_then(|(id, _)| old_items.iter().position(|(old_id, _)| old_id == id))
        .unwrap_or(0);
    let clipped = old_items
        .iter()
        .take(dropped)
        .map(|(_, text)| text.len() + 2)
        .sum::<usize>();
    let join = |items: Vec<(u64, Vec<u16>)>| {
        items
            .into_iter()
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join(&[13u16, 10][..])
    };
    let new = join(items);
    let old = join(old_items);
    if old == new {
        return;
    }
    let mut start = 0u32;
    let mut end = 0u32;
    unsafe {
        SendMessageW(
            edit,
            EM_GETSEL,
            (&mut start as *mut u32) as usize,
            (&mut end as *mut u32) as isize,
        )
    };
    let follow = start == end && near_bottom(edit);
    let view = view_line(edit);
    let (prefix, old_end, new_end) = replacement(&old[clipped..], &new);
    let clipped_lines = old[..clipped].iter().filter(|&&c| c == 10).count() as isize;
    let fragment: Vec<u16> = new[prefix..new_end].iter().copied().chain([0]).collect();
    unsafe {
        SendMessageW(edit, EM_SETREADONLY, 0, 0);
        if clipped != 0 {
            SendMessageW(edit, EM_SETSEL, 0, clipped as isize);
            SendMessageW(edit, EM_REPLACESEL, 0, wide("").as_ptr() as isize);
        }
        SendMessageW(edit, EM_SETSEL, prefix, old_end as isize);
        SendMessageW(edit, EM_REPLACESEL, 0, fragment.as_ptr() as isize);
        SendMessageW(edit, EM_SETREADONLY, 1, 0);
        if follow {
            SendMessageW(edit, EM_SETSEL, new.len(), new.len() as isize);
            SendMessageW(edit, EM_SCROLLCARET, 0, 0);
        } else {
            let start = move_offset(
                (start as usize).saturating_sub(clipped),
                prefix,
                old_end,
                new_end,
            );
            let end = move_offset(
                (end as usize).saturating_sub(clipped),
                prefix,
                old_end,
                new_end,
            );
            SendMessageW(edit, EM_SETSEL, start, end as isize);
            SendMessageW(
                edit,
                EM_LINESCROLL,
                0,
                (view - clipped_lines).max(0) - view_line(edit),
            );
        }
    }
    title(!follow);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_does_not_replace_earlier_text_or_move_selection() {
        let old: Vec<_> = "我：昨天\r\nAI：好".encode_utf16().collect();
        let new: Vec<_> = "我：昨天\r\nAI：好呀".encode_utf16().collect();
        let patch = replacement(&old, &new);
        assert_eq!(patch, (old.len(), old.len(), new.len()));
        assert_eq!(move_offset(4, patch.0, patch.1, patch.2), 4);
    }
}
