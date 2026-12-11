//! 草稿请求在后台完成，原生输入框只由窗口线程访问。
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::input::{is_composing, text_of};
use super::{SetWindowTextW, hwnd, wide, with_native};

type Version = (u64, String);
static CLIENT: OnceLock<crate::protocol_client::ProtocolClient> = OnceLock::new();
static DRAFT: OnceLock<Mutex<Sync>> = OnceLock::new();
const DEBOUNCE: Duration = Duration::from_millis(400);

#[derive(Debug, PartialEq, Eq)]
pub(in crate::pet) enum FlushError {
    Conflict,
    Failed,
}

struct Request {
    change: Option<Version>,
    reply: mpsc::Receiver<Option<Version>>,
}

#[derive(Default)]
struct Sync {
    desired: String,
    edited: bool,
    confirmed_edit: bool,
    conflict: bool,
    remote: Option<Version>,
    pending: Option<Request>,
    next_attempt: Option<Instant>,
}

impl Sync {
    fn observe(&mut self, text: String, now: Instant) {
        if text != self.desired {
            self.desired = text;
            self.edited = true;
            self.next_attempt = Some(now + DEBOUNCE);
        }
    }

    fn complete(
        &mut self,
        change: Option<Version>,
        reply: Option<Version>,
    ) -> Result<(), FlushError> {
        let remote = reply.ok_or(FlushError::Failed)?;
        if let Some((revision, sent)) = change {
            if remote.0 < revision || remote.1 != sent {
                self.conflict = true;
                return Err(FlushError::Conflict);
            }
            self.edited = self.desired != sent;
            self.confirmed_edit = true;
        } else if self.edited {
            if remote.1 == self.desired {
                self.edited = false;
                self.confirmed_edit = true;
            } else if self.conflict || !remote.1.is_empty() {
                self.conflict = true;
                return Err(FlushError::Conflict);
            }
        }
        self.conflict = false;
        self.remote = Some(remote);
        Ok(())
    }

    fn change(&self) -> Option<Version> {
        self.remote
            .as_ref()
            .map(|(revision, _)| (*revision, self.desired.clone()))
    }

    fn flush_with(
        &mut self,
        mut exchange: impl FnMut(Option<Version>) -> Option<Version>,
    ) -> Result<(), FlushError> {
        if !self.edited {
            if self.confirmed_edit {
                // 自动保存完成后，另一端仍可能改动。切换前只读核对一次。
                let remote = exchange(None).ok_or(FlushError::Failed)?;
                if remote.1 != self.desired {
                    self.edited = true;
                    self.conflict = true;
                    return Err(FlushError::Conflict);
                }
                self.remote = Some(remote);
            }
            return Ok(());
        }
        if let Some(pending) = self.pending.take() {
            match pending.reply.recv_timeout(Duration::from_secs(2)) {
                Ok(reply) => self.complete(pending.change, reply)?,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.pending = Some(pending);
                    return Err(FlushError::Failed);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(FlushError::Failed),
            }
        }
        if self.edited && (self.remote.is_none() || self.conflict) {
            self.complete(None, exchange(None))?;
        }
        if self.edited {
            let change = self.change();
            let reply = exchange(change.clone());
            self.complete(change, reply)?;
        }
        Ok(())
    }
}

fn state() -> std::sync::MutexGuard<'static, Sync> {
    DRAFT
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn install(client: crate::protocol_client::ProtocolClient) {
    let _ = CLIENT.set(client);
}

pub(super) fn poll() {
    if super::super::menu::handoff_pending() {
        return;
    }
    let Some(client) = CLIENT.get() else { return };
    let Some(input) = with_native(|n| n.input.map(hwnd)) else {
        return;
    };
    if is_composing(input) {
        return;
    }
    let now = Instant::now();
    let mut sync = state();
    sync.observe(text_of(input), now);
    let completed = sync
        .pending
        .as_ref()
        .and_then(|pending| match pending.reply.try_recv() {
            Ok(result) => Some(result),
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
            Err(mpsc::TryRecvError::Empty) => None,
        });
    if let Some(reply) = completed {
        let change = sync.pending.take().unwrap().change;
        let initial_read = sync.remote.is_none() && change.is_none();
        if sync.complete(change, reply).is_err() {
            sync.next_attempt = Some(now + Duration::from_secs(3));
        } else if initial_read && !sync.edited {
            let text = &sync.remote.as_ref().unwrap().1;
            if sync.desired != *text && unsafe { SetWindowTextW(input, wide(text).as_ptr()) } != 0 {
                sync.desired = text.clone();
            }
        }
    }
    if sync.pending.is_none()
        && !sync.conflict
        && (sync.remote.is_none() || sync.edited)
        && sync.next_attempt.is_none_or(|next| now >= next)
    {
        let change = sync.change();
        let sent = change.clone();
        let (tx, rx) = mpsc::channel();
        let client = client.clone();
        if std::thread::Builder::new()
            .name("desk-pet-draft".into())
            .spawn(move || {
                let _ = tx.send(client.shared_draft(sent));
            })
            .is_ok()
        {
            sync.pending = Some(Request { change, reply: rx });
        }
    }
}

/// 菜单冻结当前输入后，在后台确认所有本地编辑（包括空字符串）。
pub(in crate::pet) fn flush() -> Result<(), FlushError> {
    state().flush_with(|change| CLIENT.get()?.shared_draft(change))
}

/// 在菜单发起交接或聊天窗关闭前，采集尚未来得及防抖的输入。
pub(in crate::pet) fn retain_current() {
    if let Some(input) = with_native(|n| n.input.map(hwnd))
        && !is_composing(input)
    {
        state().observe(text_of(input), Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pet::menu::finish_draft_handoff;
    use crate::pet::win32::*;

    #[derive(Default)]
    struct Host {
        draft: Version,
        writes: usize,
        reject: bool,
    }

    impl Host {
        fn exchange(&mut self, change: Option<Version>) -> Option<Version> {
            if let Some((revision, text)) = change {
                self.writes += 1;
                if self.reject {
                    return None;
                }
                if revision == self.draft.0 && text != self.draft.1 {
                    self.draft = (revision + 1, text);
                }
            }
            Some(self.draft.clone())
        }
    }

    fn return_to_main(pet: &mut Sync, host: &mut Host) -> Result<Version, String> {
        let mut switched = false;
        let result = finish_draft_handoff(
            || pet.flush_with(|change| host.exchange(change)),
            || {
                switched = true;
                Ok(())
            },
        );
        assert_eq!(switched, result.is_ok());
        result.map(|()| host.exchange(None).unwrap())
    }

    #[test]
    fn roundtrip_without_opening_chat_preserves_main_draft_and_revision() {
        let mut host = Host::default();
        let main = host
            .exchange(Some((0, "主窗口留下的草稿 A".into())))
            .unwrap();
        let mut pet = Sync::default();
        assert_eq!(return_to_main(&mut pet, &mut host).unwrap(), main);
        assert_eq!(host.writes, 1, "宿主只收到主窗口写入");
    }

    #[test]
    fn roundtrip_opened_without_editing_then_explicit_native_delete() {
        let mut host = Host::default();
        let main = host
            .exchange(Some((0, "主窗口留下的草稿 A".into())))
            .unwrap();
        let mut pet = Sync::default();
        pet.complete(None, host.exchange(None)).unwrap();
        pet.desired.clone_from(&pet.remote.as_ref().unwrap().1);
        assert_eq!(return_to_main(&mut pet, &mut host).unwrap(), main);
        assert_eq!(host.writes, 1, "打开草稿只读宿主");

        let input = unsafe {
            CreateWindowExW(
                0,
                wide("EDIT").as_ptr(),
                wide(&pet.desired).as_ptr(),
                WS_POPUP | ES_MULTILINE,
                0,
                0,
                1,
                1,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null_mut(),
            )
        };
        assert!(!input.is_null());
        assert_eq!(text_of(input), main.1);
        unsafe {
            SendMessageW(input, 0x00b1, 0, -1); // EM_SETSEL：全选。
            SendMessageW(input, 0x0303, 0, 0); // WM_CLEAR：删除选区。
        }
        let cleared = text_of(input);
        unsafe { DestroyWindow(input) };
        assert!(cleared.is_empty());
        pet.observe(cleared, Instant::now());
        assert_eq!(
            return_to_main(&mut pet, &mut host).unwrap(),
            (2, String::new())
        );
        assert_eq!(host.writes, 2);
    }

    #[test]
    fn failed_or_conflicting_delete_keeps_pet_open_until_host_confirms_empty() {
        let mut host = Host {
            draft: (1, "原草稿".into()),
            ..Default::default()
        };
        let mut pet = Sync {
            desired: host.draft.1.clone(),
            remote: host.exchange(None),
            ..Default::default()
        };
        pet.observe(String::new(), Instant::now());
        host.reject = true;
        assert!(
            return_to_main(&mut pet, &mut host)
                .unwrap_err()
                .contains("连接")
        );
        assert!(pet.edited && pet.desired.is_empty());
        assert_eq!(host.draft, (1, "原草稿".into()));
        host.reject = false;
        host.exchange(Some((1, "另一端的编辑".into()))).unwrap();
        assert!(
            return_to_main(&mut pet, &mut host)
                .unwrap_err()
                .contains("已改变")
        );
        let writes = host.writes;
        assert!(return_to_main(&mut pet, &mut host).is_err());
        assert_eq!(host.writes, writes, "冲突后的重试不覆盖另一端");
        host.exchange(Some((2, String::new()))).unwrap();
        assert_eq!(
            return_to_main(&mut pet, &mut host).unwrap(),
            (3, String::new())
        );
        assert!(!pet.edited);
    }

    #[test]
    fn flushing_after_an_older_confirmation_still_saves_the_later_clear() {
        let mut host = Host {
            draft: (1, "在途的草稿".into()),
            ..Default::default()
        };
        let (tx, rx) = mpsc::channel();
        tx.send(host.exchange(None)).unwrap();
        let mut pet = Sync {
            desired: host.draft.1.clone(),
            edited: true,
            pending: Some(Request {
                change: Some((0, host.draft.1.clone())),
                reply: rx,
            }),
            ..Default::default()
        };
        pet.observe(String::new(), Instant::now());
        assert_eq!(
            return_to_main(&mut pet, &mut host).unwrap(),
            (2, String::new())
        );
        assert_eq!(host.writes, 1);
    }

    #[test]
    fn recheck_an_autosaved_clear_before_switching() {
        let mut host = Host {
            draft: (1, "原草稿".into()),
            ..Default::default()
        };
        let mut pet = Sync {
            desired: host.draft.1.clone(),
            remote: host.exchange(None),
            ..Default::default()
        };
        pet.observe(String::new(), Instant::now());
        let change = pet.change();
        pet.complete(change.clone(), host.exchange(change)).unwrap();
        host.exchange(Some((2, "自动保存后另一端的编辑".into())))
            .unwrap();
        assert!(
            return_to_main(&mut pet, &mut host)
                .unwrap_err()
                .contains("已改变")
        );
        assert!(pet.desired.is_empty());
        assert_eq!(host.draft, (3, "自动保存后另一端的编辑".into()));
        assert_eq!(host.writes, 2);
    }
}
