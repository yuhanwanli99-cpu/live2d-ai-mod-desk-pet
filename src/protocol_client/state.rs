//! 事件流与能力闭包共享的**本地状态**（S6，DESIGN §4）。
//!
//! 住在这里的五项是 DESIGN 明确点名的：latest playback、last_seq、epoch、
//! session、turn、voice_active。另外两件运行态也放这儿：宿主 shutdown 原因、
//! 不可恢复失败（宿主不可达）、配置写回进度。
//!
//! # 为什么不是「每个字段一个全局 static」
//!
//! 状态跟着 [`super::ProtocolClient`] 走：一个进程一个客户端，生命周期与主入口
//! 对齐；单测里可以起多个客户端互不串味（全局 static 做不到）。锁都很短，
//! 要么一次 `Mutex` 读写、要么一次 `Atomic`——能力闭包可能在窗线程 / ASR 线程
//! 调用，**不得**在这里做任何阻塞操作。
//!
//! # 「已投递」与「宿主快照」是两回事
//!
//! `voice_active` 记的是**已经投给本地 bridge 的发声态**，不是宿主快照的副本。
//! 快照到达时两者不一致才补一条 `VoiceStarted` / `VoiceEnded`——这是 DESIGN §4
//! 「snapshot.voice_active 与本地播放态不一致时补事件」的落点。

use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::{FrontendEventHub, FrontendEventKind, PlaybackReading};

/// 不可恢复的运行时失败（目前只有宿主不可达）。`code` 直接进 FAIL 行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fatal {
    pub code: &'static str,
    pub message: String,
}

/// 本地前端态快照（排障与单测读它；窗线程不直接读）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendState {
    pub last_seq: u64,
    pub epoch: u64,
    pub session: Option<String>,
    pub turn: Option<u64>,
    pub voice_active: bool,
}

/// 本地身份绑定（事件携带的 session / turn；仅用于可观测与快照对比）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Identity {
    session: Option<String>,
    turn: Option<u64>,
}

/// 取锁辅助：毒锁取回内值继续（窗线程 panic 不该传染给下一次调用）。
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 播放日志节流间隔：同一次发声里最多每 2 秒一条（排障够用，不刷屏）。
const PLAYBACK_LOG_INTERVAL: Duration = Duration::from_secs(2);

pub(super) struct SharedState {
    playback: Mutex<PlaybackReading>,
    last_seq: AtomicU64,
    epoch: AtomicU64,
    identity: Mutex<Identity>,
    voice_active: AtomicBool,
    shutdown: Mutex<Option<String>>,
    fatal: Mutex<Option<Fatal>>,
    stop: AtomicBool,
    /// 当前连接的可关闭句柄（连接建立后存入；断开 / 重连时替换）。
    socket: Mutex<Option<TcpStream>>,
    /// 是否成功建立过 WS（决定重连带 `after=0` 还是 `after=last_seq`）。
    saw_stream: AtomicBool,
    playback_logged: Mutex<Option<Instant>>,
    config_confirmed: AtomicU64,
    config_error: Mutex<Option<String>>,
}

impl SharedState {
    pub(super) fn new() -> Self {
        Self {
            playback: Mutex::new(PlaybackReading {
                playback_active: false,
                mouth_level: None,
            }),
            last_seq: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            identity: Mutex::new(Identity::default()),
            voice_active: AtomicBool::new(false),
            shutdown: Mutex::new(None),
            fatal: Mutex::new(None),
            stop: AtomicBool::new(false),
            socket: Mutex::new(None),
            saw_stream: AtomicBool::new(false),
            playback_logged: Mutex::new(None),
            config_confirmed: AtomicU64::new(0),
            config_error: Mutex::new(None),
        }
    }

    pub(super) fn playback(&self) -> PlaybackReading {
        *lock(&self.playback)
    }

    /// 更新最新播放读数（WS `playback` 帧）。变化 / 每 2s 记一条节流日志。
    pub(super) fn set_playback(&self, reading: PlaybackReading) {
        let previous = {
            let mut slot = lock(&self.playback);
            let previous = *slot;
            *slot = reading;
            previous
        };
        let active_changed = previous.playback_active != reading.playback_active;
        let now = Instant::now();
        let should_log = {
            let mut slot = lock(&self.playback_logged);
            let due = slot.is_none_or(|last| now.duration_since(last) >= PLAYBACK_LOG_INTERVAL);
            if active_changed || (due && previous.mouth_level != reading.mouth_level) {
                *slot = Some(now);
                true
            } else {
                false
            }
        };
        if should_log {
            // INFO 级：默认 subscriber 只开到 INFO；playback 日志按 2s 节流，
            // 不会刷屏，但真机排障能看到「宿主在不在播 / 电平有没有更新」。
            tracing::info!(
                target: "desk_pet",
                active = reading.playback_active,
                mouth = ?reading.mouth_level,
                "playback_update"
            );
        }
    }

    pub(super) fn frontend_state(&self) -> FrontendState {
        let identity = lock(&self.identity);
        FrontendState {
            last_seq: self.last_seq.load(Ordering::Relaxed),
            epoch: self.epoch.load(Ordering::Relaxed),
            session: identity.session.clone(),
            turn: identity.turn,
            voice_active: self.voice_active.load(Ordering::Relaxed),
        }
    }

    pub(super) fn shutdown(&self) -> Option<String> {
        lock(&self.shutdown).clone()
    }

    pub(super) fn fatal(&self) -> Option<Fatal> {
        lock(&self.fatal).clone()
    }

    pub(super) fn set_fatal(&self, code: &'static str, message: String) {
        let mut slot = lock(&self.fatal);
        if slot.is_none() {
            tracing::error!(target: "desk_pet", code, %message, "运行时不可恢复失败");
            *slot = Some(Fatal { code, message });
        }
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    pub(super) fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shutdown_socket();
    }

    pub(super) fn set_shutdown(&self, reason: &str) {
        let mut slot = lock(&self.shutdown);
        if slot.is_none() {
            tracing::info!(target: "desk_pet", %reason, "收到宿主 shutdown（即将关窗退出）");
            *slot = Some(reason.to_string());
        }
    }

    /// 续接游标：首次连接返回 None（只要快照），重连返回 (last_seq, epoch)。
    pub(super) fn resume_cursor(&self) -> Option<(u64, u64)> {
        if !self.saw_stream.load(Ordering::Relaxed) {
            return None;
        }
        Some((
            self.last_seq.load(Ordering::Relaxed),
            self.epoch.load(Ordering::Relaxed),
        ))
    }

    pub(super) fn note_stream_connected(&self) {
        self.saw_stream.store(true, Ordering::Relaxed);
    }

    pub(super) fn install_socket(&self, stream: TcpStream) {
        *lock(&self.socket) = Some(stream);
    }

    pub(super) fn clear_socket(&self) {
        *lock(&self.socket) = None;
    }

    /// 关掉当前 WS 连接（让阻塞中的 `read` 立刻返回）。
    fn shutdown_socket(&self) {
        if let Some(stream) = lock(&self.socket).as_ref() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub(super) fn record_config_ok(&self, confirmed: u64) {
        self.config_confirmed.store(confirmed, Ordering::Relaxed);
        *lock(&self.config_error) = None;
    }

    pub(super) fn record_config_error(&self, message: String) {
        *lock(&self.config_error) = Some(message);
    }

    pub(super) fn config_progress(&self) -> (u64, Option<String>) {
        (
            self.config_confirmed.load(Ordering::Relaxed),
            lock(&self.config_error).clone(),
        )
    }

    /// 采纳权威快照（snapshot / resync / event.snapshot 共用；DESIGN §2.6）。
    ///
    /// `advance_watermark` 的取值不是风格问题，而是续接语义的核心：
    ///
    /// - **新进程首连（after=0）**：宿主只发快照 + 后续增量，快照就是游标起点，
    ///   必须推进——否则宿主重发的旧 seq 会被当新事件执行（去重红线）；
    /// - **重连（after=N）**：宿主「先快照，再补 seq>N 的环内事件」。若此刻把
    ///   游标跳到快照的 last_seq，补发的事件会全部被判成重复——**断线期间的事件
    ///   就丢了**。所以重连场景只采纳状态（身份 / 发声态），游标留给补发事件推进；
    /// - **resync / event.snapshot**：环不覆盖或主动校准，没有补发，无条件跳到
    ///   快照游标（DESIGN §2.6 原文「丢弃 seq<=last_seq」）。
    pub(super) fn adopt_snapshot(
        &self,
        hub: &FrontendEventHub,
        snapshot: protocol::FrontendSnapshotInfo,
        advance_watermark: bool,
    ) {
        let previous_seq = self.last_seq.load(Ordering::Relaxed);
        // seq 只前进：宿主快照理应 >= 已处理序号；取 max 不因一个坏快照回退游标。
        let last_seq = if advance_watermark {
            snapshot.last_seq.max(previous_seq)
        } else {
            previous_seq
        };
        self.last_seq.store(last_seq, Ordering::Relaxed);
        self.epoch.store(snapshot.epoch, Ordering::Relaxed);
        *lock(&self.identity) = Identity {
            session: snapshot.session.clone(),
            turn: snapshot.turn,
        };
        let local_voice = self.voice_active.load(Ordering::Relaxed);
        if snapshot.voice_active != local_voice {
            let kind = if snapshot.voice_active {
                FrontendEventKind::VoiceStarted
            } else {
                FrontendEventKind::VoiceEnded
            };
            hub.publish(
                kind,
                snapshot.epoch,
                snapshot.session.clone(),
                snapshot.turn,
            );
            self.voice_active
                .store(snapshot.voice_active, Ordering::Relaxed);
            tracing::info!(
                target: "desk_pet",
                voice_active = snapshot.voice_active,
                "快照与本地发声态不一致，已补发 VoiceStarted/VoiceEnded 给气泡"
            );
        }
        // lead 复验要的证据行（形如 snapshot_adopted last_seq=<n> epoch=<e> voice_active=<b>）。
        tracing::info!(
            target: "desk_pet",
            "snapshot_adopted last_seq={} epoch={} voice_active={}",
            last_seq,
            snapshot.epoch,
            snapshot.voice_active
        );
    }

    /// 处理一条增量事件：`seq<=last_seq` 丢弃，其余投给本地 hub。
    pub(super) fn apply_event(&self, hub: &FrontendEventHub, event: protocol::FrontendEventInfo) {
        if event.seq <= self.last_seq.load(Ordering::Relaxed) {
            // lead 复验要的证据行（形如 duplicate_event_ignored seq=<n> last=<m>）。
            tracing::info!(
                target: "desk_pet",
                "duplicate_event_ignored seq={} last={}",
                event.seq,
                self.last_seq.load(Ordering::Relaxed)
            );
            return;
        }
        self.last_seq.store(event.seq, Ordering::Relaxed);
        self.epoch.store(event.epoch, Ordering::Relaxed);
        {
            let mut identity = lock(&self.identity);
            identity.session = event.session.clone();
            identity.turn = event.turn;
        }
        let kind = match event.kind.as_str() {
            protocol::event_kind::USER_LINE => Some(FrontendEventKind::UserLine {
                text: event.text.clone().unwrap_or_default(),
            }),
            protocol::event_kind::SENTENCE => Some(FrontendEventKind::Sentence {
                text: event.text.clone().unwrap_or_default(),
            }),
            protocol::event_kind::REPLY_PROGRESS => event.reply.as_ref().and_then(|progress| {
                (event.turn == Some(progress.message_id)).then(|| {
                    FrontendEventKind::ReplyProgress {
                        text: event.text.clone().unwrap_or_default(),
                        revision: progress.revision,
                        ended: progress.ended,
                    }
                })
            }),
            protocol::event_kind::VOICE_STARTED => {
                self.voice_active.store(true, Ordering::Relaxed);
                Some(FrontendEventKind::VoiceStarted)
            }
            protocol::event_kind::VOICE_ENDED => {
                self.voice_active.store(false, Ordering::Relaxed);
                Some(FrontendEventKind::VoiceEnded)
            }
            protocol::event_kind::NEW_EPOCH => {
                self.voice_active.store(false, Ordering::Relaxed);
                Some(FrontendEventKind::NewEpoch)
            }
            other => {
                // 前向兼容：宿主将来加的事件种类，旧客户端忽略而不是断言失败。
                tracing::debug!(target: "desk_pet", kind = other, "忽略未知前端事件种类");
                None
            }
        };
        if let Some(kind) = kind {
            hub.publish(kind, event.epoch, event.session, event.turn);
        }
    }
}
