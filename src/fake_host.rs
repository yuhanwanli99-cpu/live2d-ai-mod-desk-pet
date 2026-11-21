//! Fake Host / Fake UI Driver 测试骨架（desk-pet 拆分 P0，2026-11-21）。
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
//!   `voice_active` / `phase` 状态、溢出时按权威快照 resync。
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
/// - `Overflow` → 必须以 `snapshot` resync（**不**用残余旧事件拼状态）；
/// - `VoiceStarted` 置 playing，`VoiceEnded` / `NewEpoch` 收口。
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FakeUiState {
    pub voice_active: bool,
    pub epoch: u64,
    pub last_user_line: Option<String>,
    pub sentences: Vec<String>,
    /// 溢出 resync 次数（观测用）。
    pub resyncs: u64,
}

impl FakeUiState {
    /// 一帧：先排空事件，再（若有溢出）按权威快照收口。
    pub fn poll(&mut self, rx: &live2d_ai_mod_system::FrontendEventReceiver) {
        let mut overflowed = false;
        while let Some(item) = rx.try_recv() {
            match item {
                FrontendEventItem::Event(ev) => {
                    self.epoch = ev.epoch;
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
            let snap = rx.snapshot();
            self.epoch = snap.epoch;
            self.voice_active = snap.voice_active;
            self.resyncs += 1;
        }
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

/// UI driver：正常序列 UserLine → Sentence → VoiceStarted → VoiceEnded。
#[test]
fn fake_ui_driver_tracks_a_normal_turn() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "你好".to_string(),
        },
        1,
        None,
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "第一句".to_string(),
        },
        1,
        None,
    );
    host.hub.publish(FrontendEventKind::VoiceStarted, 1, None);

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.voice_active);
    assert_eq!(ui.last_user_line.as_deref(), Some("你好"));
    assert_eq!(ui.sentences, vec!["第一句".to_string()]);
    assert_eq!(ui.epoch, 1);

    host.hub.publish(FrontendEventKind::VoiceEnded, 1, None);
    ui.poll(&rx);
    assert!(!ui.voice_active, "VoiceEnded 后必须收口");
    assert_eq!(ui.resyncs, 0, "正常路径不触发 resync");
}

/// UI driver 溢出契约：VoiceEnded 被挤掉也不得永久 Playing
///（Overflow → 权威快照 resync；这正是 P2 关窗/慢消费场景的守卫）。
#[test]
fn fake_ui_driver_never_sticks_playing_after_overflow() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");
    // 容量 2：VoiceStarted 被 VoiceEnded 挤掉（VoiceEnded 存活但 VoiceStarted 丢失）。
    host.hub.publish(FrontendEventKind::VoiceStarted, 7, None);
    host.hub.publish(FrontendEventKind::VoiceEnded, 7, None);
    host.hub.publish(FrontendEventKind::VoiceEnded, 7, None); // 触发溢出

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(ui.resyncs >= 1, "溢出必须触发 resync");
    assert!(!ui.voice_active, "快照收口：不得卡在 Playing");
    assert_eq!(ui.epoch, 7);
}

/// 关窗（close 订阅）后不再积累队列：close 后 publish 的内容 poll 不到。
#[test]
fn fake_ui_driver_close_stops_accumulation() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(4).expect("enabled");
    host.hub.publish(FrontendEventKind::VoiceStarted, 1, None);
    rx.close();
    host.hub.publish(FrontendEventKind::VoiceEnded, 1, None);

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(!ui.voice_active, "close 后快照是唯一事实源");
    assert_eq!(ui.sentences.len(), 0);
}
