//! Fake Host / Fake UI Driver 测试骨架（desk-pet 拆分 P0 + M1R + M1R2 返修）。
//!
//! # 定位
//!
//! P2（原生前端完整迁入本仓）之前，本仓没有任何窗口 / 帧循环 / 事件消费可测。
//! 这套骨架先把**宿主能力的测试替身**（fake host）与 **UI 消费侧的最小驱动**
//!（fake UI driver）立起来，让 M1 的通用 Host API 契约在本仓就有一组
//! 「Mod 侧视角」的回归：
//!
//! - fake host：用 mod-system 的公开构造器拼一份**全能力可控**的假宿主
//!   （readiness / frontend events / playback / speech / model catalog /
//!   own config / app launcher），**不依赖** live2d-ai-desktop；
//! - fake UI driver：P2 UI 控制器的雏形——按帧轮询前端事件通道、维护
//!   `voice_active` / `phase` 状态、按事件身份（epoch / session / turn）
//!   隔离旧轮、溢出 / 重开时按权威快照 resync。
//!
//! P2 迁移 UI 控制器时，这套骨架直接升级为控制器的单测底座（fake 替身不变，
//! driver 被真实现替换）。**P0 不改任何生产行为**：本文件只在 `cfg(test)`。
//!
//! # M1R3 返修要点（本轮：合同简化）
//!
//! - **快照宿主单调权威**：hub（M 仓）拒绝旧 epoch / 同 epoch 旧 turn 的
//!   事件改写快照身份或重新置 Playing；`session=None` 是**全局桶**（不清
//!   已知 session）、`turn=None` 不清已知 turn。消费端 resync **无条件
//!   采纳**快照（`apply_snapshot` 纯采纳）——旧「消费端自行防回退」合同
//!   废弃（全新订阅者没有旧绑定可比，无法保证 reopen 正确）。
//! - **两个新反例**：旧 VoiceStarted 不得经快照重开 Playing；全新消费者
//!   reopen 直接拿到权威快照（含 Playing=true）。
//! - **Own Config 单在飞**（与 M 仓真实 writer 同款）：pending>0 时新提交
//!   拒绝；confirmed==seq 成为确定的成功判定。fake 的 `submit` 同步实现
//!   这条合同。
//!
//! # M1R2 返修要点（历史）
//!
//! - **reducer 身份修正**：同 epoch 内「新 turn 的事件」= 合法换会话/推进
//!   （旧实现误判 foreign）；旧 turn 一律隔离（不得回写文本/点亮发声/回退
//!   绑定）；`session=None` 是全局桶（生效不重绑，不当作任何会话的通配）。
//! - **真实溢出反例**：容量 2 + 发布 VoiceEnded → NewEpoch → Sentence ×2，
//!   被挤掉的确实是 **VoiceEnded 与 NewEpoch**（以 `consumed_kinds` 证明
//!   存活的只有两条 Sentence），快照收口并恢复完整身份。
//! - **fake capabilities 可控化**：playback / ASR / say / catalog / launcher
//!   全部带可设探针（不再是固定答案）；own config 严格区分「已入队」与
//!   「已落盘」。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use live2d_ai_mod_system::{
    FrontendEvent, FrontendEventHub, FrontendEventItem, FrontendEventKind, HostReadinessSignal,
    ModAppLauncher, ModModelCatalog, ModOwnConfig, ModPlayback, ModServices, ModSpeechRecognizer,
    ModelCatalog, ModelCatalogEntry, OwnConfigStatus, PlaybackReading, SpeechAudio, SpeechError,
    SpeechRequest,
};

// ------------------------------------------------------------ FakeOwnConfig

/// Fake own-config 状态机：与 M 仓真实 writer 同款语义（M1R3 单在飞）。
///
/// - `submit`：**单在飞**——已有一笔未决（队列非空）时拒绝（`None`）；
///   否则分配**提交序号**（per-Mod 从 1 起，单调）并入队，返回序号；
/// - `persist_one`：**显式**消化一笔排队 patch（测试扮演后台 writer）——
///   成功 → `confirmed_version` = 该笔序号；失败 → 记 `last_error`，确认
///   不推进（等 `pending == 0` 后 `confirmed == seq` 相等判定，确定语义）；
/// - `status`：pending / confirmed_version / last_error 如实。
///
/// 与旧 fake 的本质区别：**「已入队」≠「已落盘」**——submit 之后
/// confirmed 仍是旧值，必须等 persist_one 才推进。
#[derive(Default)]
pub(crate) struct FakeOwnConfig {
    /// 排队中的 (提交序号, patch)（单在飞：至多一条）。
    queue: Vec<(u64, serde_json::Value)>,
    /// 全部提交过的 patch（按提交序号升序）。
    pub log: Vec<(u64, serde_json::Value)>,
    next_seq: u64,
    confirmed: u64,
    last_error: Option<String>,
}

impl FakeOwnConfig {
    fn submit(&mut self, patch: serde_json::Value) -> Option<u64> {
        if !self.queue.is_empty() {
            return None;
        }
        self.next_seq += 1;
        let seq = self.next_seq;
        self.queue.push((seq, patch.clone()));
        self.log.push((seq, patch));
        Some(seq)
    }

    /// 消化一笔排队 patch（成功 / 失败由调用方决定）。
    pub fn persist_one(&mut self, ok: bool) {
        let Some(seq) = self.queue.first().map(|(s, _)| *s) else {
            return;
        };
        self.queue.remove(0);
        if ok {
            self.confirmed = seq;
            self.last_error = None;
        } else {
            self.last_error = Some("fake 持久化失败（目录只读之类的）".to_string());
        }
    }

    fn status(&self) -> OwnConfigStatus {
        OwnConfigStatus {
            pending: self.queue.len() as u32,
            confirmed_version: self.confirmed,
            last_error: self.last_error.clone(),
        }
    }
}

// ---------------------------------------------------------------- FakeHost

/// Fake host：七项能力的**可控**假实现 + 探针。
///
/// M1R2：全部能力带可设状态（不再是固定答案）——测试先 `set_*` 再观察
/// Mod 侧读数，双向可验证。
pub(crate) struct FakeHost {
    /// readiness 信号端（测试里扮演「start_server bind 成功」）。
    pub readiness_signal: HostReadinessSignal,
    /// 前端事件 hub（测试里扮演「supervisor emit 投影发布」）。
    pub hub: Arc<FrontendEventHub>,
    /// playback 读数探针：`set_playback` 覆盖。
    pub playback_reading: Arc<Mutex<PlaybackReading>>,
    /// ASR 结果探针：`set_asr` 覆盖（可设错误）。
    pub asr_result: Arc<Mutex<Result<String, SpeechError>>>,
    /// say 调用记录 + 返回值开关（`set_say_ok`）。
    pub say_calls: Arc<Mutex<Vec<String>>>,
    say_ok: Arc<AtomicBool>,
    /// 模型目录探针：`set_catalog` 覆盖（默认 None = 宿主没扫到）。
    pub catalog: Arc<Mutex<Option<ModelCatalog>>>,
    /// launcher 探针：`set_launcher_url` 覆盖（None = 端口未就绪）。
    pub launcher_url: Arc<Mutex<Option<String>>>,
    /// own config 状态机（`persist_one` 推进确认序号）。
    pub own_config: Arc<Mutex<FakeOwnConfig>>,
}

impl FakeHost {
    /// 拼一份全能力可用的假宿主（含 UI 侧等待用的 readiness 句柄）。
    pub fn services() -> (ModServices, Self) {
        let (readiness, readiness_signal) = live2d_ai_mod_system::readiness_channel();
        let hub = Arc::new(FrontendEventHub::new());

        let playback_reading = Arc::new(Mutex::new(PlaybackReading {
            playback_active: true,
            mouth_level: Some(0.5),
        }));
        let asr_result: Arc<Mutex<Result<String, SpeechError>>> =
            Arc::new(Mutex::new(Ok("假识别结果".to_string())));
        let say_calls: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let say_ok = Arc::new(AtomicBool::new(true));
        let catalog: Arc<Mutex<Option<ModelCatalog>>> = Arc::new(Mutex::new(None));
        let launcher_url: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let own_config: Arc<Mutex<FakeOwnConfig>> = Arc::new(Mutex::new(FakeOwnConfig::default()));

        let playback_for_read = Arc::clone(&playback_reading);
        let asr_for_cap = Arc::clone(&asr_result);
        let say_calls_for_cap = Arc::clone(&say_calls);
        let say_ok_for_cap = Arc::clone(&say_ok);
        let catalog_for_cap = Arc::clone(&catalog);
        let launcher_for_cap = Arc::clone(&launcher_url);
        let own_config_for_submit = Arc::clone(&own_config);
        let own_config_for_status = Arc::clone(&own_config);

        let services = ModServices::new(
            live2d_ai_mod_system::ModActionSender::new(|_| false),
            live2d_ai_mod_system::SaySender::new(move |text: String| {
                say_calls_for_cap.lock().unwrap().push(text);
                say_ok_for_cap.load(Ordering::Acquire)
            }),
            live2d_ai_mod_system::ModEventSender::new(|_, _| true),
            live2d_ai_mod_system::ModLogger::new(|_, _| {}),
        )
        .with_readiness(readiness)
        .with_frontend_events(live2d_ai_mod_system::FrontendEvents::new(Arc::clone(&hub)))
        .with_playback(ModPlayback::new(move || *playback_for_read.lock().unwrap()))
        .with_speech(ModSpeechRecognizer::new(move |req| {
            assert_eq!(req.audio_kind, SpeechAudio::Wav);
            asr_for_cap.lock().unwrap().clone()
        }))
        .with_model_catalog(ModModelCatalog::new(move || {
            catalog_for_cap.lock().unwrap().clone()
        }))
        .with_own_config(ModOwnConfig::new(
            "desk-pet",
            move |_id, patch| own_config_for_submit.lock().unwrap().submit(patch),
            move |_id| own_config_for_status.lock().unwrap().status(),
        ))
        .with_app_launcher(ModAppLauncher::new(move || {
            launcher_for_cap.lock().unwrap().clone()
        }));

        (
            services,
            Self {
                readiness_signal,
                hub,
                playback_reading,
                asr_result,
                say_calls,
                say_ok,
                catalog,
                launcher_url,
                own_config,
            },
        )
    }

    /// 覆盖 playback 读数（如 cpal 故障降级：false + None）。
    pub fn set_playback(&self, reading: PlaybackReading) {
        *self.playback_reading.lock().unwrap() = reading;
    }

    /// 覆盖 ASR 结果（含错误路径）。
    pub fn set_asr(&self, result: Result<String, SpeechError>) {
        *self.asr_result.lock().unwrap() = result;
    }

    /// 覆盖 say 的返回值（false = 无 supervisor / 拒绝）。
    pub fn set_say_ok(&self, ok: bool) {
        self.say_ok.store(ok, Ordering::Release);
    }

    /// 覆盖模型目录（None = 宿主没扫到模型）。
    pub fn set_catalog(&self, catalog: Option<ModelCatalog>) {
        *self.catalog.lock().unwrap() = catalog;
    }

    /// 覆盖 launcher URL（None = 端口未就绪）。
    pub fn set_launcher_url(&self, url: Option<String>) {
        *self.launcher_url.lock().unwrap() = url;
    }
}

// --------------------------------------------------------- FakeUiState

/// Fake UI driver：P2 UI 控制器的雏形（纯状态机，无窗口 / 线程）。
///
/// 契约要点（对应 mod-system `frontend.rs` 模块头注 + M1R2 返修）：
/// - 每帧 `poll` 轮询通道（非阻塞）；
/// - **身份判定**（M1R2 修正）：
///   * 旧 epoch → 隔离；
///   * 新 epoch → 换代，整体重绑（epoch / session / turn 全以事件为准）；
///   * 同 epoch、**更新 turn** → 新一轮：合法推进 / 换会话，整体重绑；
///   * 同 epoch、**旧 turn** → 旧轮回写，隔离（文本不追加、不得点亮发声、
///     绑定不得回退）；
///   * 同轮（turn 相等或任一方缺 turn）→ 会话一致才生效；`session=None`
///     的匿名事件按当前绑定解释（生效但**不重绑**），不当通配符；
/// - `Overflow` → 必须以 `snapshot` resync，且快照身份**不得回退**
///   （宿主快照 = 最后一次发布，不保证单调）；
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
    /// 最近一次 poll 实际消费的事件种类（观测用：证明溢出丢的是谁）。
    pub consumed_kinds: Vec<FrontendEventKind>,
}

/// 同 epoch 下对一条事件的判定。
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// 新 epoch 或新 turn：整体重绑身份后生效。
    AdoptIdentity,
    /// 同轮 / 匿名：状态生效但绑定不动。
    KeepIdentity,
    /// 旧 epoch / 旧 turn / 串台：隔离。
    Isolate,
}

impl FakeUiState {
    fn classify(&self, ev: &FrontendEvent) -> Verdict {
        // 旧 epoch：迟到 / 串台，一律隔离。
        if ev.epoch < self.epoch {
            return Verdict::Isolate;
        }
        // 新 epoch：换代事实权威，整体重绑（含 None 身份——换代覆盖一切）。
        if ev.epoch > self.epoch {
            return Verdict::AdoptIdentity;
        }
        // 同 epoch：先比 turn（都已知时）。
        if let (Some(cur), Some(t)) = (self.turn, ev.turn) {
            return match t.cmp(&cur) {
                std::cmp::Ordering::Greater => Verdict::AdoptIdentity, // 新轮：合法换会话/推进
                std::cmp::Ordering::Less => Verdict::Isolate,          // 旧轮回写
                std::cmp::Ordering::Equal => match (&self.session, &ev.session) {
                    (Some(cur_s), Some(s)) if s == cur_s => Verdict::KeepIdentity,
                    (None, Some(_)) => Verdict::AdoptIdentity, // 尚未绑定：接受并绑定
                    _ if self.session.is_none() && ev.session.is_none() => Verdict::KeepIdentity,
                    // 同轮不同会话 = 串台；None = 全局桶（宿主归一化后的
                    // 全局事实，不属于任何会话）：生效但不重绑。
                    (Some(_), None) => Verdict::KeepIdentity,
                    (Some(_), Some(_)) => Verdict::Isolate,
                    (None, None) => Verdict::KeepIdentity,
                },
            };
        }
        // 任一方缺 turn：会话一致（或全局桶 None——宿主归一化后的全局
        // 事实，不属于任何会话，生效不重绑）才生效；不重绑。
        match (&self.session, &ev.session) {
            (Some(cur), Some(s)) if s == cur => Verdict::KeepIdentity,
            (None, Some(_)) => Verdict::AdoptIdentity,
            (None, None) => Verdict::KeepIdentity,
            (Some(_), None) => Verdict::KeepIdentity,
            (Some(_), Some(_)) => Verdict::Isolate,
        }
    }

    fn apply_kind(&mut self, kind: &FrontendEventKind) {
        match kind {
            FrontendEventKind::UserLine { text } => self.last_user_line = Some(text.clone()),
            FrontendEventKind::Sentence { text } => self.sentences.push(text.clone()),
            FrontendEventKind::VoiceStarted => self.voice_active = true,
            FrontendEventKind::VoiceEnded | FrontendEventKind::NewEpoch => {
                self.voice_active = false;
            }
        }
    }

    /// 一帧：先排空事件（身份判定），再（若有溢出）按权威快照收口。
    pub fn poll(&mut self, rx: &live2d_ai_mod_system::FrontendEventReceiver) {
        let mut overflowed = false;
        self.consumed_kinds.clear();
        while let Some(item) = rx.try_recv() {
            match item {
                FrontendEventItem::Event(ev) => {
                    self.consumed_kinds.push(ev.kind.clone());
                    match self.classify(&ev) {
                        Verdict::AdoptIdentity => {
                            self.epoch = ev.epoch;
                            self.session = ev.session.clone();
                            self.turn = ev.turn;
                            self.apply_kind(&ev.kind);
                        }
                        Verdict::KeepIdentity => self.apply_kind(&ev.kind),
                        Verdict::Isolate => self.stale_ignored += 1,
                    }
                }
                FrontendEventItem::Overflow { .. } => overflowed = true,
            }
        }
        if overflowed {
            // 溢出后的残余旧事件不可信：按权威快照整体收口（单调保护见下）。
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

    /// 按快照恢复——**无条件采纳**（M1R3）。
    ///
    /// 宿主保证快照单调权威（hub 拒绝旧 epoch / 旧 turn 事件改写身份或
    /// 重新置 Playing；None 不清已知身份）：消费端不再需要自行防回退
    /// ——旧合同「每个新消费者自己猜」对全新订阅者（reopen，无旧绑定
    /// 可比）根本无法保证正确。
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
    assert_eq!(s.own_config.submit(serde_json::json!({"skin": "x"})), None);
}

/// 全能力接线 + **每个探针可控**（M1R2：不再有固定答案）。
#[test]
fn fake_host_wires_and_controls_every_capability() {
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

    // playback 探针：默认读数 + 覆盖（cpal 故障降级）。
    assert_eq!(
        services.playback.read(),
        PlaybackReading {
            playback_active: true,
            mouth_level: Some(0.5),
        }
    );
    host.set_playback(PlaybackReading {
        playback_active: false,
        mouth_level: None,
    });
    assert_eq!(
        services.playback.read(),
        PlaybackReading {
            playback_active: false,
            mouth_level: None,
        },
        "cpal 故障降级读数必须如实可控"
    );

    // ASR 探针：默认成功 + 覆盖错误。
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
    host.set_asr(Err(SpeechError::Unconfigured));
    assert_eq!(
        services
            .speech
            .recognize(SpeechRequest {
                audio: b"RIFF".to_vec(),
                audio_kind: SpeechAudio::Wav,
            })
            .err(),
        Some(SpeechError::Unconfigured)
    );

    // say 探针：调用被记录 + 返回值可控。
    assert!(services.say_tx.say("宠物窗第一句"));
    host.set_say_ok(false);
    assert!(!services.say_tx.say("第二句被拒"));
    assert_eq!(
        *host.say_calls.lock().unwrap(),
        vec!["宠物窗第一句".to_string(), "第二句被拒".to_string()]
    );

    // catalog 探针：默认 None（宿主没扫到），设值后如实返回。
    assert_eq!(services.model_catalog.catalog(), None);
    let cat = ModelCatalog {
        root: std::path::PathBuf::from("/fake/models"),
        builtin_rel_path: "bai/runtime/bai.model3.json".to_string(),
        entries: vec![ModelCatalogEntry {
            name: "bai".to_string(),
            rel_path: "bai/runtime/bai.model3.json".to_string(),
        }],
    };
    host.set_catalog(Some(cat.clone()));
    assert_eq!(services.model_catalog.catalog(), Some(cat));

    // launcher 探针：None（端口未就绪）→ URL。
    assert_eq!(services.app_launcher.open(), None);
    host.set_launcher_url(Some("http://127.0.0.1:18080/app/".to_string()));
    assert_eq!(
        services.app_launcher.open(),
        Some("http://127.0.0.1:18080/app/".to_string())
    );
}

/// Own config 的「已入队 ≠ 已落盘」语义（M1R2）：
/// submit 拿到提交序号、pending 增加，但 confirmed **不**推进；测试显式
/// persist_one（扮演后台 writer）后才确认；失败则跳号 + last_error。
#[test]
fn own_config_submit_is_queued_not_persisted_until_writer_confirms() {
    let (services, host) = FakeHost::services();

    let seq1 = services
        .own_config
        .submit(serde_json::json!({"skin": "a/b.model3.json"}))
        .expect("入队成功");
    assert_eq!(seq1, 1, "提交序号从 1 起");
    // M1R3 单在飞：上一笔未落定时新提交必须被拒（None，不分配序号）。
    assert_eq!(
        services
            .own_config
            .submit(serde_json::json!({"opacity": 0.9})),
        None,
        "单在飞：pending=1 时新提交拒绝"
    );
    let st = services.own_config.status();
    assert_eq!(st.pending, 1, "已入队（且只有一笔）");
    assert_eq!(st.confirmed_version, 0, "尚未落盘：confirmed 不得推进");
    assert_eq!(st.last_error, None);

    // UI 若此刻把 confirmed 当「已保存」就是错的——先落盘第一笔。
    host.own_config.lock().unwrap().persist_one(true);
    let st = services.own_config.status();
    assert_eq!(st.pending, 0);
    assert_eq!(st.confirmed_version, seq1, "确认的是提交序号（相等判定）");

    // 第二笔提交后**失败**：跳号痕迹 + last_error，confirmed 不动。
    let seq2 = services
        .own_config
        .submit(serde_json::json!({"opacity": 0.7}))
        .expect("入队成功");
    assert_eq!(seq2, 2);
    host.own_config.lock().unwrap().persist_one(false);
    let st = services.own_config.status();
    assert_eq!(st.pending, 0);
    assert_eq!(st.confirmed_version, seq1, "失败笔不推进确认");
    assert!(st.last_error.is_some(), "失败原因必须可见");

    // 第三笔成功：confirmed 跳到 3（跳号 = #2 失败痕迹）。
    let seq3 = services
        .own_config
        .submit(serde_json::json!({"hit": "through"}))
        .expect("入队成功");
    assert_eq!(seq3, 3);
    host.own_config.lock().unwrap().persist_one(true);
    let st = services.own_config.status();
    assert_eq!(st.confirmed_version, 3);
    assert_eq!(st.last_error, None, "最近一次成功清掉错误");
    // 提交日志带序号，顺序完整。
    let log = host.own_config.lock().unwrap();
    assert_eq!(
        log.log.iter().map(|(s, _)| *s).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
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

/// M1R2：同 epoch 内**新 turn 的另一会话**事件 = 合法换会话（用户切到
/// 会话 B 发了新消息），必须接受并重绑——旧 reducer 把它误判成 foreign
/// 隔离掉，UI 永远停在旧会话。
#[test]
fn same_epoch_session_switch_with_newer_turn_is_legitimate() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(8).expect("enabled");

    // 会话 A 的第 7 轮。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "会话A的话".to_string(),
        },
        1,
        Some("sess-a".to_string()),
        Some(7),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.session.as_deref(), Some("sess-a"));

    // 同 epoch、会话 B 的**新**轮（turn 8）：合法换会话。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "会话B的新消息".to_string(),
        },
        1,
        Some("sess-b".to_string()),
        Some(8),
    );
    ui.poll(&rx);
    assert_eq!(ui.stale_ignored, 0, "合法换会话不得被隔离");
    assert_eq!(ui.session.as_deref(), Some("sess-b"), "绑定到新会话");
    assert_eq!(ui.turn, Some(8));
    assert_eq!(ui.last_user_line.as_deref(), Some("会话B的新消息"));
}

/// M1R2：**旧 turn** 的事件不得回写——文本不追加、不得点亮发声、
/// epoch/session/turn 绑定不得回退（旧 reducer 无 turn 比较，旧轮的
/// Sentence / VoiceStarted 都能改新轮状态）。
#[test]
fn stale_turn_events_cannot_write_back_into_new_turn() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    // 推进到 turn 5 并收口。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(5),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        1,
        Some("s1".to_string()),
        Some(5),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert!(!ui.voice_active);
    assert_eq!(ui.turn, Some(5));

    // 旧轮（turn 4）的 Sentence + VoiceStarted：全部隔离。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "旧轮迟到的一句".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(4),
    );
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        1,
        Some("s1".to_string()),
        Some(4),
    );
    ui.poll(&rx);

    assert_eq!(ui.stale_ignored, 2, "旧轮事件全部隔离");
    assert!(ui.sentences.is_empty(), "旧轮文本不得追加");
    assert!(!ui.voice_active, "旧轮 VoiceStarted 不得点亮发声");
    assert_eq!(ui.turn, Some(5), "turn 绑定不得回退");
    assert_eq!(ui.epoch, 1);
}

/// M1R2：`session=None` 不是通配符——匿名事件按当前绑定解释、生效但
/// **不重绑**；带别的会话 id 的事件在无法比 turn 时宁可隔离（防混合身份）。
#[test]
fn none_session_is_not_a_wildcard() {
    let (services, host) = FakeHost::services();
    let rx = services.frontend_events.subscribe(16).expect("enabled");

    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "绑定会话".to_string(),
        },
        1,
        Some("s1".to_string()),
        Some(3),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(ui.session.as_deref(), Some("s1"));

    // 同轮匿名事件（session=None）：按当前绑定解释，生效但不重绑。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "匿名同轮的一句".to_string(),
        },
        1,
        None,
        Some(3),
    );
    ui.poll(&rx);
    assert_eq!(ui.sentences, vec!["匿名同轮的一句".to_string()]);
    assert_eq!(ui.session.as_deref(), Some("s1"), "None 不得改写绑定");
    assert_eq!(ui.stale_ignored, 0);

    // 完全匿名（无 session 无 turn）但 epoch 匹配：同上，生效不重绑。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "彻底匿名的行".to_string(),
        },
        1,
        None,
        None,
    );
    ui.poll(&rx);
    assert_eq!(ui.last_user_line.as_deref(), Some("彻底匿名的行"));
    assert_eq!(ui.session.as_deref(), Some("s1"));

    // **旧 turn** 的匿名 Sentence（None 也救不了旧轮）：隔离——匿名不是
    // 通配符，不得借 None 把旧轮文本写进当前会话状态。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "旧轮匿名的一句".to_string(),
        },
        1,
        None,
        Some(2),
    );
    ui.poll(&rx);
    assert_eq!(ui.stale_ignored, 1, "旧 turn 的匿名事件必须隔离");
    assert!(
        !ui.sentences.iter().any(|s| s.contains("旧轮匿名")),
        "旧轮匿名文本不得写入"
    );

    // 无法比 turn 的**异会话**事件：隔离（宁可拒掉也不混合身份）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "别会话的匿名turn事件".to_string(),
        },
        1,
        Some("s2".to_string()),
        None,
    );
    ui.poll(&rx);
    assert_eq!(ui.stale_ignored, 2);
    assert_eq!(ui.session.as_deref(), Some("s1"));
    assert_eq!(ui.last_user_line.as_deref(), Some("彻底匿名的行"));
}

/// M1R2 真实溢出反例：VoiceStarted 已被消费（UI 进入 Playing）之后，
/// 发布 VoiceEnded → NewEpoch → Sentence ×2（容量 2）。
/// **被挤掉的是 VoiceEnded 与 NewEpoch**（以 `consumed_kinds` 证明存活
/// 的只有两条 Sentence）；残余不可信，快照收口并恢复完整身份。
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

    // 容量 2 塞 4 条：VoiceEnded、NewEpoch 被挤出，存活两条 Sentence。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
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
            text: "新代句子甲".to_string(),
        },
        4,
        Some("s3".to_string()),
        Some(10),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子乙".to_string(),
        },
        4,
        Some("s3".to_string()),
        Some(10),
    );

    ui.poll(&rx);
    // 反例证明：存活的两条都是 Sentence——VoiceEnded 与 NewEpoch 确实丢了。
    assert_eq!(ui.consumed_kinds.len(), 2);
    assert!(
        ui.consumed_kinds
            .iter()
            .all(|k| matches!(k, FrontendEventKind::Sentence { .. })),
        "存活事件必须只有 Sentence（VoiceEnded/NewEpoch 已被挤出），got: {:?}",
        ui.consumed_kinds
    );
    // 收口：不得永久 Playing。
    assert!(!ui.voice_active, "快照收口：不得卡在 Playing");
    // 快照身份恢复：epoch=4（最后发布的 Sentence 乙）、session/turn 同源。
    assert_eq!(ui.epoch, 4, "快照必须恢复最新 epoch");
    assert_eq!(ui.session.as_deref(), Some("s3"));
    assert_eq!(ui.turn, Some(10));
    assert!(ui.resyncs >= 1, "溢出必须触发 resync");
}

/// M1R3：快照身份由**宿主保证单调权威**——迟到的旧身份事件（epoch 3）
/// 即使是最后一次发布，hub 也不让它改写快照。消费端 resync 无条件采纳
/// 快照即可得到正确身份（旧合同「消费端自行防回退」已废弃——那对
/// 全新订阅者根本无法保证）。
#[test]
fn snapshot_identity_is_host_authoritative() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");

    // UI 正常推进到 epoch 5 / s5 / turn 9（经事件，非快照）。
    host.hub.publish(
        FrontendEventKind::NewEpoch,
        5,
        Some("s5".to_string()),
        Some(9),
    );
    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    assert_eq!(
        (ui.epoch, ui.session.as_deref(), ui.turn),
        (5, Some("s5"), Some(9))
    );

    // 宿主异常时序：两条新代事件后，**最后一条**发布的是迟到的旧身份
    // 事件（epoch 3 的 VoiceEnded）——容量 2 → 溢出。宿主单调权威：
    // 这条旧事件对快照完全无效。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子甲".to_string(),
        },
        5,
        Some("s5".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "新代句子乙".to_string(),
        },
        5,
        Some("s5".to_string()),
        Some(9),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded, // 迟到的旧代收口（最后发布）
        3,
        Some("s3".to_string()),
        Some(7),
    );

    ui.poll(&rx);
    // 溢出 → 快照 resync：快照身份仍是权威的 (5, s5, 9)——宿主拒绝了
    // 旧事件的改写，消费端无条件采纳也是对的。
    assert!(ui.resyncs >= 1);
    assert_eq!(ui.epoch, 5, "宿主权威：旧事件不得改写快照 epoch");
    assert_eq!(ui.session.as_deref(), Some("s5"));
    assert_eq!(ui.turn, Some(9));
    // voice_active 取快照（NewEpoch 已收口 → false）。
    assert!(!ui.voice_active);
}

/// M1R3 反例一：**旧 VoiceStarted 快照**——当前代已收口后，迟到的旧代
/// VoiceStarted 不得经快照让新轮重新进入 Playing（旧合同下消费端只采
/// voice_active、不比身份，会踩这个坑；现在宿主直接拒绝旧事件）。
#[test]
fn stale_voice_started_cannot_reopen_playing_via_snapshot() {
    let (services, host) = FakeHost::services();
    let rx = services
        .frontend_events
        .subscribe(2)
        .expect("fake host 能力可用");

    // 当前代：开嗓 → 收口（快照 voice_active=false）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        6,
        Some("s6".to_string()),
        Some(11),
    );
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        6,
        Some("s6".to_string()),
        Some(11),
    );
    // 迟到的旧代 VoiceStarted（epoch 5）：对快照无效（不置真）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        5,
        Some("s5".to_string()),
        Some(10),
    );
    // 当前代再一句（触发容量 2 溢出，逼消费端走快照 resync）。
    host.hub.publish(
        FrontendEventKind::Sentence {
            text: "当前代句子".to_string(),
        },
        6,
        Some("s6".to_string()),
        Some(11),
    );

    let mut ui = FakeUiState::default();
    ui.poll(&rx);
    // 快照 resync：voice_active=false（旧 VoiceStarted 被宿主拒绝），
    // 身份是当前代 (6, s6, 11)。
    assert!(ui.resyncs >= 1);
    assert!(!ui.voice_active, "旧 VoiceStarted 不得经快照重开 Playing");
    assert_eq!(ui.epoch, 6);
    assert_eq!(ui.session.as_deref(), Some("s6"));
    assert_eq!(ui.turn, Some(11));
}

/// M1R3 反例二：**全新消费者 reopen**——新订阅者没有任何旧绑定可比，
/// 快照必须是它唯一且正确的恢复依据（这正是旧「消费端防回退」合同
/// 无法覆盖的场景）。
#[test]
fn fresh_consumer_reopen_adopts_authoritative_snapshot() {
    let (services, host) = FakeHost::services();
    // 宿主正在播放第 4 代、会话 s4、turn 8。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        4,
        Some("s4".to_string()),
        Some(8),
    );
    // 全新消费者（FakeUiState::default，无任何旧绑定）订阅 + reopen：
    let rx = services.frontend_events.subscribe(4).expect("enabled");
    let mut ui = FakeUiState::default();
    ui.reopen(&rx);
    // 无条件采纳快照 → 直接拿到权威状态（含 Playing=true）。
    assert!(ui.voice_active, "全新消费者按快照恢复播放态");
    assert_eq!(ui.epoch, 4);
    assert_eq!(ui.session.as_deref(), Some("s4"));
    assert_eq!(ui.turn, Some(8));
    assert_eq!(ui.resyncs, 1);
    // 历史不重放。
    assert!(ui.sentences.is_empty());
    assert_eq!(ui.last_user_line, None);
}

/// close → reopen 全周期（M1R2 扩充）：
/// 1) 播放中关窗（close）→ 之后的 publish **不积累**（重开拿不到旧事件）；
/// 2) 宿主**仍在播放**时重开 → 快照恢复 Playing=true（旧测试只验了
///    「已收口 → false」，没验恢复播放）；
/// 3) 重开后**再 poll 一帧**（无新事件）→ 旧文本不得凭空重放；
/// 4) 重开后的新事件正常消费。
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
    // 关窗期间宿主继续发声（还没收口）。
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

    // 第一段重开：宿主此刻在播另一句（快照 voice_active=true）——
    // 重开必须恢复 Playing，而不是默认静音。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s1".to_string()),
        Some(2),
    );
    let rx2 = services.frontend_events.subscribe(4).expect("enabled");
    ui.reopen(&rx2);
    assert_eq!(ui.resyncs, 1);
    assert!(
        ui.voice_active,
        "重开以快照恢复：宿主仍在播放 → Playing=true"
    );
    assert_eq!(ui.epoch, 2, "快照身份恢复");

    // 重开后再 poll 一帧（无新事件）：关窗期间的旧文本不得重放。
    ui.poll(&rx2);
    assert!(
        ui.consumed_kinds.is_empty(),
        "重开订阅不重放历史（本帧无新事件）"
    );
    assert!(
        !ui.sentences.iter().any(|s| s.contains("关窗期间")),
        "关窗期间的事件不得在任何路径重放"
    );
    assert!(ui.voice_active, "无新事件时播放态保持");

    // 重开后的新事件正常消费。
    host.hub.publish(
        FrontendEventKind::VoiceEnded,
        2,
        Some("s1".to_string()),
        Some(2),
    );
    ui.poll(&rx2);
    assert!(!ui.voice_active, "重开后新事件正常生效");
}

/// 旧 epoch / 串台事件必须被隔离（M1R2 语义修正后）：
/// - 旧 epoch 一律隔离；
/// - 同 epoch、**同轮**的不同会话 = 串台，隔离；
/// - 同 epoch、旧 turn 的不同会话 = 旧轮回写，隔离；
/// - 同 epoch、**新 turn** 的不同会话 = 合法换会话（见上一个用例）。
#[test]
fn stale_epoch_and_cross_talk_events_are_isolated() {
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
    // 同 epoch 同 turn 但别的会话（串台，不是合法换会话）。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s9".to_string()),
        Some(5),
    );
    // 同 epoch 旧 turn 的别的会话（旧轮回写）。
    host.hub.publish(
        FrontendEventKind::UserLine {
            text: "旧轮别会话的行".to_string(),
        },
        2,
        Some("s9".to_string()),
        Some(4),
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
    assert_eq!(ui.stale_ignored, 4, "四条迟到/串台事件全部被隔离");
    assert_eq!(ui.epoch, 2, "epoch 绑定不得回退");
    assert_eq!(ui.session.as_deref(), Some("s2"));
    assert_eq!(ui.turn, Some(5));
    assert_eq!(ui.last_user_line, None, "旧轮文本不得写入");

    // 当前会话的正常事件照常生效。
    host.hub.publish(
        FrontendEventKind::VoiceStarted,
        2,
        Some("s2".to_string()),
        Some(5),
    );
    ui.poll(&rx);
    assert!(ui.voice_active, "当前会话事件正常生效");
    assert_eq!(ui.stale_ignored, 4);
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
