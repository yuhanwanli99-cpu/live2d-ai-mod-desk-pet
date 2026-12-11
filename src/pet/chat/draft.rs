//! 跨窗口草稿同步。协议等待在后台完成，HWND 始终只由窗口线程访问。
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::input::{is_composing, text_of};
use super::{SetWindowTextW, hwnd, wide, with_native};

type Version = (u64, String);
type Reply = mpsc::Receiver<Option<Version>>;
static CLIENT: OnceLock<crate::protocol_client::ProtocolClient> = OnceLock::new();
static DRAFT: Mutex<Sync> = Mutex::new(Sync {
    last_edit: None,
    desired: String::new(),
    remote: None,
    pending: None,
});

struct Sync {
    last_edit: Option<Instant>,
    desired: String,
    remote: Option<Version>,
    pending: Option<Reply>,
}

pub(crate) fn install(client: crate::protocol_client::ProtocolClient) {
    let _ = CLIENT.set(client);
}

pub(super) fn poll() {
    let Some(client) = CLIENT.get() else { return };
    let Some(input) = with_native(|n| n.input.map(hwnd)) else {
        return;
    };
    if is_composing(input) {
        return;
    }
    let text = text_of(input);
    let now = Instant::now();
    let mut state = DRAFT.lock().unwrap_or_else(|e| e.into_inner());
    let completed = state
        .pending
        .as_ref()
        .and_then(|reply| match reply.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
            Err(mpsc::TryRecvError::Empty) => None,
        });
    if let Some(result) = completed {
        state.pending = None;
        if let Some(remote) = result {
            let initial = state.remote.is_none();
            // 只在首次打开且本地仍为空时填入共享草稿。
            if initial && state.desired.is_empty() && text.is_empty() && !remote.1.is_empty() {
                unsafe {
                    SetWindowTextW(input, wide(&remote.1).as_ptr());
                }
                state.desired = remote.1.clone();
                state.remote = Some(remote);
                return;
            }
            state.remote = Some(remote);
        } else {
            state.last_edit = Some(now + Duration::from_secs(3));
        }
    }
    if text != state.desired {
        state.desired = text;
        state.last_edit = Some(now);
    }
    let due = state
        .last_edit
        .is_none_or(|at| now >= at + Duration::from_millis(400));
    if due
        && state.pending.is_none()
        && state
            .remote
            .as_ref()
            .is_none_or(|(_, text)| *text != state.desired)
    {
        let change = state
            .remote
            .as_ref()
            .map(|(revision, _)| (*revision, state.desired.clone()));
        let (tx, rx) = mpsc::channel();
        let client = client.clone();
        if std::thread::Builder::new()
            .name("desk-pet-draft".into())
            .spawn(move || {
                let _ = tx.send(client.shared_draft(change));
            })
            .is_ok()
        {
            state.pending = Some(rx);
        }
    }
}

/// 菜单在线程上读到最新一笔草稿，再允许宿主打开主窗口。
pub(in crate::pet) fn flush() {
    let Some(client) = CLIENT.get() else { return };
    let mut state = DRAFT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pending) = state.pending.take()
        && let Ok(Some(result)) = pending.recv_timeout(Duration::from_secs(2))
    {
        state.remote = Some(result);
    }
    let current = state.remote.clone().or_else(|| client.shared_draft(None));
    if let Some((revision, text)) = current
        && text != state.desired
    {
        state.remote = client.shared_draft(Some((revision, state.desired.clone())));
    }
}

pub(in crate::pet) fn retain_current() {
    if let Some(input) = with_native(|n| n.input.map(hwnd))
        && !is_composing(input)
    {
        DRAFT.lock().unwrap_or_else(|e| e.into_inner()).desired = text_of(input);
    }
}
