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
//! # M1R4R 返修要点（按其合同实现 reducer；**hub 端到端待 rev bump 后验证**）
//!
//! - **turn 只能由 UserLine 推进**：VoiceStarted / VoiceEnded / NewEpoch 携带
//!   更高 turn 一律隔离（m1r4r 反例）；首见 turn 也必须来自 UserLine。
//! - **会话三态**：`session=Some` = 命名；`session=None + turn=Some` = 全局桶；
//!   两者都 None = 未绑定。全局桶里的**命名事件**按异会话隔离（开嗓/收口
//!   都不生效）；`session=None` 的普通事件才在全局桶生效。
//! - **缺 turn + 显式异会话** → 隔离（含收口）；同会话/全局桶才按 unproven
//!   处理（身份不动、开嗓拒绝、收口仍采纳）。
//! - **更高 epoch 不清已有身份**：新 epoch 只推进 epoch；身份只在「UserLine
//!   且 turn 前进」时整体重绑（session=None → 全局桶）。
//! - **快照单调由宿主保证**：消费端 `apply_snapshot` 纯采纳；溢出等价性
//!   测试用「收口事实真丢失」的序列证明 snapshot 必须起作用。
//! - M 仓 M1R4R 的增量 API（`OwnConfigLedger` 等）在 M 提交并 bump rev 之前
//!   无法同步进本 fake——仍 pinned `8282f882`，rev bump 待授权。
//!
//! # M1R3 返修要点（历史：合同简化）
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
///   不推进。`confirmed_version` 只表示「最近一次成功」，逐笔终态以 M 仓
///   `OwnConfigLedger::outcome(seq)` 为准（本 fake 暂未镜像该增量 API）；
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
/// - **身份判定**（M1R4R，与宿主 hub 同一合同）：
///   * 旧 epoch → 隔离；
///   * 新 epoch → **只推进 epoch**（携带身份才重绑，`None` 不清已知绑定；
///     缺 turn 且已绑定 turn 时按 unproven：不开嗓、收口照做）；
///   * 同 epoch、**更新 turn** → 权威轮次起点：整体重绑（`session=None`
///     = 全局桶，**清除**命名会话）；首见 turn（None→Some）同样绑定；
///   * 同 epoch、**旧 turn** → 旧轮回写，隔离；
///   * 同轮 / 缺 turn → **显式异会话一律隔离**（含收口；**全局桶里的命名
///     事件也算异会话**）；同会话或全局桶才生效，缺 turn 且已绑定 turn 时
///     按 unproven（不开嗓、收口照做）；
///   * 非 UserLine 携带**未来 turn** → 完全隔离（turn 只能由 UserLine 推进）；
/// - `Overflow` → 以 `snapshot` resync；快照单调由**宿主保证**，消费端
///   `apply_snapshot` 纯采纳、不做自己的防回退；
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
    /// 同 epoch 内的**新 turn**：整体重绑身份（含 `session=None` → 全局桶）。
    AdoptIdentity,
    /// 同轮 / 匿名：状态生效但绑定不动（会话尚未绑定时可补绑）。
    KeepIdentity,
    /// **缺 turn 且本地已绑定 turn**（对齐宿主）：无法证明属于当前轮——
    /// 身份不动、**开嗓拒绝**；收口事实（VoiceEnded / NewEpoch）仍生效
    /// （全局桶的收口不能把 UI 永久卡在 Playing）。
    Unproven,
    /// 旧 epoch / 旧 turn / **显式异会话**（含缺 turn 的异会话事件）：
    /// 完全隔离（会话隔离优先，收口也不得作用于当前会话）。
    Isolate,
    /// **新 epoch**：推进 epoch；携带身份才重绑（`None` 不清已知绑定），
    /// 缺 turn 且已绑定 turn 时按 unproven 处理。与宿主 hub 一致。
    AdvanceEpoch,
}

/// 会话绑定的三态（从公开字段推导）：`session=Some` = 命名；`session=None`
/// 且 `turn=Some` = 全局桶（turn 只由 UserLine 建立，它同时决定会话）；两者
/// 都 None = 尚未绑定。这样 reopen 后也能区分「全局轮里的命名事件」。
enum Binding<'a> {
    Unbound,
    Global,
    Named(&'a str),
}

impl FakeUiState {
    fn binding(&self) -> Binding<'_> {
        match (self.session.as_deref(), self.turn) {
            (Some(s), _) => Binding::Named(s),
            (None, Some(_)) => Binding::Global,
            (None, None) => Binding::Unbound,
        }
    }

    fn classify(&self, ev: &FrontendEvent) -> Verdict {
        // 旧 epoch：迟到 / 串台，一律隔离。
        if ev.epoch < self.epoch {
            return Verdict::Isolate;
        }
        let is_user_line = matches!(ev.kind, FrontendEventKind::UserLine { .. });
        // 非 UserLine 携带不同 turn（含「高 epoch + 高 turn」与低 turn）：
        // 不可信，**先于** epoch 分支隔离（否则高 epoch 会绕过检查）。
        if !is_user_line && ev.turn.is_some() && self.turn != ev.turn {
            return Verdict::Isolate;
        }
        // 不是「权威新轮」的事件，命名会话必须与当前绑定一致（含全局桶；
        // 缺 turn 的 UserLine 也算）——未绑定时允许补绑。
        let advances_turn =
            is_user_line && ev.turn.is_some_and(|t| self.turn.is_none_or(|cur| t > cur));
        if !advances_turn {
            match (&ev.session, self.binding()) {
                (Some(s), Binding::Named(bound)) if s != bound => return Verdict::Isolate,
                (Some(_), Binding::Global) => return Verdict::Isolate,
                _ => {}
            }
        }
        // 新 epoch：只推进 epoch（具体重绑规则见 poll 的 AdvanceEpoch 分支）。
        if ev.epoch > self.epoch {
            return Verdict::AdvanceEpoch;
        }
        if let (Some(cur), Some(t)) = (self.turn, ev.turn) {
            return match t.cmp(&cur) {
                std::cmp::Ordering::Greater => Verdict::AdoptIdentity,
                std::cmp::Ordering::Less => Verdict::Isolate,
                std::cmp::Ordering::Equal => match (&ev.session, self.binding()) {
                    (Some(s), Binding::Named(cur_s)) if s != cur_s => Verdict::Isolate,
                    _ => Verdict::KeepIdentity,
                },
            };
        }
        // 本地尚未绑定 turn：只有 UserLine 能绑定。
        if ev.turn.is_some() {
            return Verdict::AdoptIdentity;
        }
        // 缺 turn 且本地已绑定 turn：同会话 / 全局桶 → unproven。
        if self.turn.is_some() {
            return Verdict::Unproven;
        }
        Verdict::KeepIdentity
    }

    fn apply_kind(&mut self, kind: &FrontendEventKind) {
        match kind {
            FrontendEventKind::ReplyProgress { .. } => {}
            FrontendEventKind::UserLine { text } => self.last_user_line = Some(text.clone()),
            FrontendEventKind::Sentence { text } => self.sentences.push(text.clone()),
            FrontendEventKind::VoiceStarted => self.voice_active = true,
            FrontendEventKind::VoiceEnded | FrontendEventKind::NewEpoch => {
                self.voice_active = false;
            }
        }
    }

    /// 消费一条事件（reducer 的**唯一**状态转移入口）。
    ///
    /// 单独暴露给测试：D 仓 `--locked` 钉在 M1R3 契约上，`hub.publish`
    /// 的宿主侧语义可能落后于 M1R4R 合同；reducer 级反例用合成事件直接
    /// 验证消费端契约（rev bump 后再补 hub 端到端等价）。
    fn apply_event(&mut self, ev: &FrontendEvent) {
        self.consumed_kinds.push(ev.kind.clone());
        match self.classify(ev) {
            Verdict::AdoptIdentity => {
                // 权威新轮：整体重绑（session=None → 全局桶）。
                self.epoch = ev.epoch;
                self.session = ev.session.clone();
                self.turn = ev.turn;
                self.apply_kind(&ev.kind);
            }
            Verdict::AdvanceEpoch => {
                // 新 epoch：epoch 单调前进；身份只在事件携带时更新
                //（None 不清已知绑定，与宿主 hub 一致）。
                self.epoch = ev.epoch;
                let unproven = ev.turn.is_none() && self.turn.is_some();
                if unproven {
                    match ev.kind {
                        // 缺 turn 的旧开嗓不得重开 Playing。
                        FrontendEventKind::VoiceStarted => self.stale_ignored += 1,
                        // 收口 / 文本事实仍生效。
                        _ => self.apply_kind(&ev.kind),
                    }
                } else if matches!(ev.kind, FrontendEventKind::UserLine { .. })
                    && ev.turn.is_some_and(|t| self.turn.is_none_or(|cur| t > cur))
                {
                    // 权威新轮（只有 UserLine）：整体重绑。
                    self.session = ev.session.clone();
                    self.turn = ev.turn;
                    self.apply_kind(&ev.kind);
                } else {
                    if ev.session.is_some() {
                        self.session = ev.session.clone();
                    }
                    self.apply_kind(&ev.kind);
                }
            }
            Verdict::KeepIdentity => {
                // 会话尚未绑定时补绑（首见），不覆盖已知会话。
                if self.session.is_none() && ev.session.is_some() {
                    self.session = ev.session.clone();
                }
                self.apply_kind(&ev.kind);
            }
            Verdict::Unproven => match ev.kind {
                // 开嗓被拒：缺 turn 无法证明当前轮。
                FrontendEventKind::VoiceStarted => self.stale_ignored += 1,
                // 收口与文本事实仍生效（会话已验证一致 / 全局桶）。
                _ => self.apply_kind(&ev.kind),
            },
            Verdict::Isolate => self.stale_ignored += 1,
        }
    }

    /// 一帧：先排空事件（身份判定），再（若有溢出）按权威快照收口。
    pub fn poll(&mut self, rx: &live2d_ai_mod_system::FrontendEventReceiver) {
        let mut overflowed = false;
        self.consumed_kinds.clear();
        while let Some(item) = rx.try_recv() {
            match item {
                FrontendEventItem::Event(ev) => self.apply_event(&ev),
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

    /// 测试入口：直接按给定快照模拟「全新消费者 reopen」（不依赖宿主版本）。
    #[cfg(test)]
    fn reopen_snapshot(&mut self, snap: live2d_ai_mod_system::FrontendSnapshot) {
        self.apply_snapshot(snap);
        self.resyncs += 1;
    }

    /// 按快照恢复——**无条件采纳**（宿主侧单调权威合同）。
    ///
    /// 宿主保证快照单调（hub 拒绝旧 epoch / 旧 turn / 显式异会话事件改写
    /// 身份或重新置 Playing；`None` 不清已知身份；只有权威新 turn 的全局桶
    /// `UserLine` 会把会话置回 `None`）：消费端**不做**自己的防回退——
    /// 对全新订阅者（reopen，无旧绑定可比）那套启发式根本无法保证正确。
    fn apply_snapshot(&mut self, snap: live2d_ai_mod_system::FrontendSnapshot) {
        self.epoch = snap.epoch;
        self.session = snap.session.clone();
        self.turn = snap.turn;
        self.voice_active = snap.voice_active;
    }
}

mod capabilities;
mod events;
mod identity;
mod windows;
