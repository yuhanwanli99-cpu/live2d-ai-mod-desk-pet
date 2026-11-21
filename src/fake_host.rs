//! Fake Host / Fake UI Driver 测试骨架（desk-pet 拆分 P0 + M1R 补测，2026-11-21）。
//!
//! # 定位
//!
//! P2（原生前端完整迁入本仓）之前，本仓没有任何窗口 / 帧循环 / 事件消费可测。
//! 这套骨架先把**宿主能力的测试替身**（fake host）与 **UI 消费侧的最小驱动**
//!（fake UI driver）立起来，让 M1 的通用 Host API 契约在本仓就有一组
//! 「Mod 侧视角」的回归：
//!
//! - fake host：用 mod-system 的公开构造器拼一份全能力的假宿主
//!   （readiness / frontend events / playback / speech / model catalog /
//!   own config / app launcher），**不依赖** live2d-ai-desktop；
//! - fake UI driver：P2 UI 控制器的雏形——按帧轮询前端事件通道、维护
//!   `voice_active` / `phase` 状态、按事件身份（epoch / session / turn）
//!   隔离旧轮、溢出 / 重开时按权威快照 resync。
//!
//! P2 迁移 UI 控制器时，这套骨架直接升级为控制器的单测底座（fake 替身不变，
//! driver 被真实现替换）。**P0 不改任何生产行为**：本文件只在 `cfg(test)`。
//!
//! # 为什么不用真宿主
//!
//! 真宿主（desktop 的 cli_entry 装配）链着 supervisor / cpal / reqwest——
//! 本仓的红线是「不依赖 live2d-ai-desktop」。mod-system 的能力类型自带
//! 公开构造器（`readiness_channel` / `FrontendEventHub::new` / `ModPlayback::new`
//! …），恰好就是宿主侧注入点——拿它们当测试替身，与真宿主走**同一条契约**。
//!
//! # M1R 补测要点（返修包）
//!
//! - **溢出反例**：VoiceStarted 已被消费（UI 进入 Playing）后，VoiceEnded 与
//!   NewEpoch **都被挤掉**——残余事件不可信，必须由权威快照收口，且快照要能
//!   恢复 epoch / session / turn 身份（`overflow_resync_recovers_identity`）。
//! - **close → reopen**：关窗后不积累队列；重开**不重放**旧事件，播放状态由
//!   快照恢复（`close_then_reopen_restores_playback_state_from_snapshot`）。
//! - **旧 epoch / session 隔离**：换代后迟到的旧轮事件不得污染新状态
//!   （`stale_epoch_and_session_events_are_isolated`）。

use std::sync::Arc;
use std::time::Duration;

use live2d_ai_mod_system::{
    FrontendEventHub, FrontendEventItem, FrontendEventKind, HostReadinessSignal, ModAppLauncher,
    ModModelCatalog, ModOwnConfig, ModPlayback, ModServices, ModSpeechRecognizer, OwnConfigStatus,
    PlaybackReading, SpeechAudio, SpeechError, SpeechRequest,
};

/// Fake host：七项能力的假实现 + 控制它们的探针。
pub(crate) struct FakeHost {
    /// readiness 信号端（测试里扮演「start_server bind 成功」）。
    pub readiness_signal: HostReadinessSignal,
    /// 前端事件 hub（测试里扮演「supervisor emit 投影发布」）。
    pub hub: Arc<FrontendEventHub>,
    /// own config 提交记录（`Vec<patch>`；确认版本由测试手动推进）。
    pub own_config_log: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
}

impl FakeHost {
    /// 拼一份全能力可用的假宿主（含 UI 侧等待用的 readiness 句柄）。
    pub fn services() -> (ModServices, Self) {
        let (readiness, readiness_signal) = live2d_ai_mod_system::readiness_channel();
        let hub = Arc::new(FrontendEventHub::new());
        let own_config_log: Arc<std::sync::Mutex<Vec<serde_json::Value>>> =
            Arc::new(std::sync::Mutex::new(Vec::new()));

        let log_for_submit = Arc::clone(&own_config_log);
        let log_for_status = Arc::clone(&own_config_log);
        let services = ModServices::new(
            live2d_ai_mod_system::ModActionSender::new(|_| false),
            live2d_ai_mod_system::SaySender::new(|_| true),
            live2d_ai_mod_system::ModEventSender::new(|_, _| true),
            live2d_ai_mod_system::ModLogger::new(|_, _| {}),
        )
        .with_readiness(readiness)
        .with_frontend_events(live2d_ai_mod_system::FrontendEvents::new(Arc::clone(&hub)))
        .with_playback(ModPlayback::new(|| PlaybackReading {
            playback_active: true,
            mouth_level: Some(0.5),
        }))
        .with_speech(ModSpeechRecognizer::new(|req| {
            assert_eq!(req.audio_kind, SpeechAudio::Wav);
            Ok("假识别结果".to_string())
        }))
        .with_model_catalog(ModModelCatalog::new(|| None))
        .with_own_config(ModOwnConfig::new(
            "desk-pet",
            move |_id, patch| {
                log_for_submit.lock().unwrap().push(patch);
                true
            },
            move |_id| {
                let n = log_for_status.lock().unwrap().len() as u64;
                OwnConfigStatus {
                    pending: 0,
                    confirmed_version: n,
                    last_error: None,
                }
            },
        ))
        .with_app_launcher(ModAppLauncher::new(|| None));

        (
            services,
            Self {
                readiness_signal,
                hub,
                own_config_log,
            },
        )
    }
}

/// Fake UI driver：P2 UI 控制器的雏形（纯状态机，无窗口 / 线程）。
///
/// 契约要点（对应 mod-system `frontend.rs` 模块头注）：
/// - 每帧 `poll` 轮询通道（非阻塞）；
/// - 事件带身份（epoch / session / turn）：**旧 epoch** 或**别的 session**
///   的事件一律隔离（计数不消费），新 epoch 才换代绑定；
/// - `VoiceStarted` 置 playing，`VoiceEnded` / `NewEpoch` 收口；
/// - `Overflow` → 必须以 `snapshot` resync（**不**用残余旧事件拼状态）；
/// - 重开（close 后重新 subscribe）→ 不重放历史，直接按快照恢复。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FakeUiState {
    pub voice_active: bool,
    pub epoch: u64,
    pub session: Option<String>,
    pub turn: Option<u64>,
    pub last_user_line: Option<String>,
    pub sentences: Vec<String>,
    /// 溢出 / 重开 resync 次数（观测用）。
    pub resyncs: u64,
    /// 被身份隔离拒掉的旧事件数（观测用）。
    pub stale_ignored: u64,
}

impl FakeUiState {
    /// 一帧：先排空事件（旧身份隔离），再（若有溢出）按权威快照收口。
    pub fn poll(&mut self, rx: &live2d_ai_mod_system::FrontendEventReceiver) {
        let mut overflowed = false;
        while let Some(item) = rx.try_recv() {
            match item {
                FrontendEventItem::Event(ev) => {
                    // 身份隔离：旧 epoch、或绑定 session 之外的会话事件，
                    // 不得污染当前 UI 状态（迟到事件 / 跨会话串台）。
                    let stale_epoch = ev.epoch < self.epoch;
                    let foreign_session = self
                        .session
                        .as_ref()
                        .is_some_and(|cur| ev.session.as_ref().is_some_and(|s| s != cur));
                    if stale_epoch || foreign_session {
                        self.stale_ignored += 1;
                        continue;
                    }
                    self.epoch = ev.epoch;
                    if ev.session.is_some() {
                        self.session = ev.session.clone();
                    }
                    self.turn = ev.turn;
                    match ev.kind {
                        FrontendEventKind::UserLine { text } => {
                            self.last_user_line = Some(text);
                        }
                        FrontendEventKind::Sentence { text } => self.sentences.push(text),
                        FrontendEventKind::VoiceStarted => self.voice_active = true,
                        FrontendEventKind::VoiceEnded | FrontendEventKind::NewEpoch => {
                            self.voice_active = false;
                        }
                    }
                }
                FrontendEventItem::Overflow { .. } => overflowed = true,
            }
        }
        if overflowed {
            // 溢出后的残余旧事件不可信：按权威快照整体收口。
            self.apply_snapshot(rx.snapshot());
            self.resyncs += 1;
        }
    }

    /// 重开：close 后重新 subscribe 得到新接收端，**不重放**历史，
    /// 直接按权威快照恢复（含播放状态与身份）。
    pub fn reopen(&mut self, rx: &live2d_ai_mod_system::FrontendEventReceiver) {
        self.apply_snapshot(rx.snapshot());
        self.resyncs += 1;
    }

    fn apply_snapshot(&mut self, snap: live2d_ai_mod_system::FrontendSnapshot) {
        self.epoch = snap.epoch;
        self.session = snap.session.clone();
        self.turn = snap.turn;
        self.voice_active = snap.voice_active;
    }
}

// ------------------------------------------------------------------ 测试

/// 默认 `ModServices`（无宿主注入）必须**全能力不可用**——
/// 「Mod 能察觉 host_capability_unavailable」是 P2 start 检查的地基。
#[test]
fn default_services_report_every_frontend_capability_unavailable() {
    let s = ModServices::new(
        live2d_ai_mod_system::ModActionSender::new(|_| false),
        live2d_ai_mod_system::SaySender::new(|_| true),
        live2d_ai_mod_system::ModEventSender::new(|_, _| true),
        live2d_ai_mod_system::ModLogger::new(|_, _| {}),
    );
    assert!(!s.readiness.enabled());
    assert!(!s.frontend_events.enabled());
    assert!(!s.playback.enabled());
    assert!(!s.speech.enabled());
    assert!(!s.model_catalog.enabled());
    assert!(!s.own_config.enabled());
    assert!(!s.app_launcher.enabled());
    // 缺失语义如实：订阅不到、读数静音、识别 Unconfigured、URL None。
    assert!(s.frontend_events.subscribe(8).is_none());
    assert_eq!(s.playback.read().mouth_level, None);
    assert_eq!(
        s.speech
            .recognize(SpeechRequest {
                audio: vec![1],
                audio_kind: SpeechAudio::Wav,
            })
            .err(),
        Some(SpeechError::Unconfigured)
    );
    assert_eq!(s.app_launcher.open(), None);
    assert!(!s.own_config.submit(serde_json::json!({"skin": "x"})));
}

#[test]
fn fake_host_wires_all_capabilities() {
    let (services, host) = FakeHost::services();
    assert!(services.readiness.enabled());
    assert!(services.frontend_events.enabled());
    assert!(services.playback.enabled());
    assert!(services.speech.enabled());
    assert!(services.model_catalog.enabled());
    assert!(services.own_config.enabled());
    assert!(services.app_launcher.enabled());

    // readiness：bind（假）后 UI 线程立刻拿到端口。
    host.readiness_signal.publish(18080);
    assert_eq!(
        services.readiness.wait_ready(Duration::from_millis(50)),
        Some(live2d_ai_mod_system::HostReady { port: 18080 })
    );
    // playback / speech / own config 的假实现行为。
    assert_eq!(
        services.playback.read(),
        PlaybackReading {
            playback_active: true,
            mouth_level: Some(0.5),
        }
    );
    assert_eq!(
        services
            .speech
            .recognize(SpeechRequest {
                audio: b"RIFF".to_vec(),
                audio_kind: SpeechAudio::Wav,
            })
            .as_deref(),
        Ok("假识别结果")
    );
    assert!(services.own_config.submit(serde_json::json!({"skin": "a"})));
    assert_eq!(host.own_config_log.lock().unwrap().len(), 1);
    assert_eq!(services.own_config.status().confirmed_version, 1);
}

/// UI driver：正常序列 UserLine → Sentence → VoiceStarted → VoiceEnded，
/// 身份（epoch / session / turn）随事件推进。
#[test]
fn fake_ui_driver_tracks_a_normal_turn_with_identity() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "你好".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(7),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "第一句".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(7),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(7),
    );

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);
    assert_eq!(ui.last_user_line.as_deref(), Some("你好"));
    assert_eq!(ui.sentences, vec!["第一句".to_string()]);
    assert_eq!(ui.epoch, 1);
    assert_eq!(ui.session.as_deref(), Some("s1"));
    assert_eq!(ui.turn, Some(7));
    assert_eq!(ui.stale_ignored, 0);

    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(7),
    );
    ui.poll(&rx);
    assert!(!ui.voice_active, "VoiceEnded 后必须收口");
    assert_eq!(ui.resyncs, 0, "正常路径不触发 resync");
}

/// M1R 溢出反例：VoiceStarted **已被消费**（UI 进入 Playing）之后，
/// VoiceEnded 与 NewEpoch **都被挤掉**（容量 2 塞 4 条）。
/// 残余事件不可信，唯一收口依据是权威快照——且快照必须恢复
/// epoch / session / turn 身份，不得只给一个裸 `voice_active`。
#[test]
fn overflow_resync_recovers_identity_and_closes_playing() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");

    // 第 3 轮、会话 s2、turn 9：UI 消费 VoiceStarted，进入 Playing。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        3,
        Some("s2".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active, "前置：UI 已进入 Playing");

    // 容量 2 塞 4 条：VoiceEnded 与 NewEpoch 都被挤掉（lost ≥ 2），
    // 残留的是新代的两条 Sentence。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        3,
        Some("s2".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "换代前最后一句".to_string(),
        },
        3,
        Some("s2".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::NewEpoch,
        4,
        Some("s3".to_string()),
        Some(10),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代第一句".to_string(),
        },
        4,
        Some("s3".to_string()),
        Some(10),
    );

    ui.poll(&rx);
    // 收口：不得永久 Playing。
    assert!(!ui.voice_active, "快照收口：不得卡在 Playing");
    // 快照身份恢复：epoch=4（NewEpoch 之后的最后发布）、session/turn 同源。
    assert_eq!(ui.epoch, 4, "快照必须恢复最新 epoch");
    assert_eq!(ui.session.as_deref(), Some("s3"));
    assert_eq!(ui.turn, Some(10));
    assert!(ui.resyncs >= 1, "溢出必须触发 resync");
    // 残余事件在 resync 前被排空但状态以快照为准：句子内容不可作为事实断言。
}

/// close → reopen 全周期：
/// 1) 播放中关窗（close）→ 之后的 publish **不积累**（重开拿不到旧事件）；
/// 2) 重开**不重放**历史，但播放状态由权威快照恢复；
/// 3) 宿主随后 VoiceEnded，重开的窗正常收口。
///
/// 取代 P0 版 `fake_ui_driver_close_stops_accumulation`——那个测试的断言
/// 在「事件从未被消费」的前提下空洞成立，测不出积累与否。
#[test]
fn close_then_reopen_restores_playback_state_from_snapshot() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(4).expect("enabled");

    // 播放中关窗：VoiceStarted 已消费，UI Playing。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(1),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active, "前置：关窗时正在播放");

    rx.close();
    // 关窗期间宿主继续发声并结束。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "关窗期间的一句".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(1),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(1),
    );
    // 关窗的旧接收端：恒 None（非空断言：逐条排空也要是空的）。
    let mut drained = 0;
    while rx.try_recv().is_some() {
        drained += 1;
    }
    assert_eq!(drained, 0, "close 后不得再消费任何事件");

    // 重开：新订阅不重放历史，但按快照恢复播放状态（此刻宿主已收口 → false）。
    let rx2 = services.frontend_events.subscribe(4).expect("enabled");
    ui.reopen(&rx2);
    assert_eq!(ui.resyncs, 1);
    assert!(!ui.voice_active, "重开以快照恢复：宿主已 VoiceEnded");
    assert_eq!(ui.epoch, 1);
    assert_eq!(
        ui.sentences,
        Vec::<String>::new(),
        "重开不重放：关窗期间的句子不得出现"
    );

    // 重开后的新事件正常消费。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s1".to_string()),
        Some(2),
    );
    ui.poll(&rx2);
    assert!(ui.voice_active, "重开后新事件正常生效");
}

/// 旧 epoch / 别的 session 的迟到事件必须被隔离：
/// 换代到 epoch 2 / s2 后，epoch 1 与 session s1 的事件都不得改变状态。
#[test]
fn stale_epoch_and_session_events_are_isolated() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    // 换代：epoch 2、会话 s2、turn 5，未在发声。
    host.hub.publish(
        FrontendEventKind::NewEpoch,
        2,
        Some("s2".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(
        (ui.epoch, ui.session.as_deref(), ui.turn),
        (2, Some("s2"), Some(5))
    );

    // 迟到的旧轮事件：旧 epoch 的 VoiceStarted（不得点亮发声）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(4),
    );
    // 同 epoch 但别的会话的 VoiceStarted（不得串台）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s9".to_string()),
        Some(5),
    );
    // 旧 epoch 的 VoiceEnded（不得污染 turn / epoch 绑定）。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(4),
    );
    ui.poll(&rx);

    assert!(!ui.voice_active, "旧轮 VoiceStarted 不得点亮发声");
    assert_eq!(ui.stale_ignored, 3, "三条迟到事件全部被隔离");
    assert_eq!(ui.epoch, 2, "epoch 绑定不得回退");
    assert_eq!(ui.session.as_deref(), Some("s2"));
    assert_eq!(ui.turn, Some(5));

    // 当前会话的正常事件照常生效。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s2".to_string()),
        Some(5),
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "当前会话事件正常生效");
    assert_eq!(ui.stale_ignored, 3);
}

/// 溢出契约（P0 原始场景保留）：VoiceStarted 被挤掉也不得永久 Playing。
#[test]
fn fake_ui_driver_never_sticks_playing_after_overflow() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");
    // 容量 2：VoiceStarted 被 VoiceEnded 挤掉（VoiceEnded 存活但 VoiceStarted 丢失）。
    host.hub
        .publish(FrontendEventKind::VoiceStarted, 7, None, None);
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 7, None, None);
    host.hub
        .publish(FrontendEventKind::VoiceEnded, 7, None, None); // 触发溢出

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.resyncs >= 1, "溢出必须触发 resync");
    assert!(!ui.voice_active, "快照收口：不得卡在 Playing");
    assert_eq!(ui.epoch, 7);
}
