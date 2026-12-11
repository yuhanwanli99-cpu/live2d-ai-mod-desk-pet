//! 宠物窗 ↔ 宿主的**唯一接线点**（旁路，2026-11-17 长期陪伴）。
//!
//! # 纪律
//!
//! - **窗没开时不分配通道**：`std::sync::mpsc` 只在窗线程的
//!   [`open_events`] 里创建；此前 [`publish`] 是纯粹的 no-op。于是
//!   `/app/`（Flutter Web）与并入前逐字一致，不会为了一个不存在的窗
//!   去抢事件、抢麦克风、抢播放器。
//! - **不新开 HTTP 回路**：`say` 走宿主注入的 say 出口
//!   （`SupervisorHandle::say` 的闭包），不打自己的 `/api/v1/voice/asr`；
//!   识别走宿主能力 `ModSpeechRecognizer`（密钥 / URL / 超时全留宿主）。
//! - **不新起播放器**：出声仍是宿主那一路；这里只转发「这句开始 / 这句结束」
//!   两个事实给气泡，口型电平读宿主能力 `ModPlayback`。
//! - 只订阅四类**前端事实**：`Sentence`（= 已交给合成的那一句，来源
//!   `TextDelta`/`EngineEvent::SentenceVoiced`）、`UserLine`、`VoiceStarted`、
//!   `VoiceEnded` / `NewEpoch`（`/stop` 打断时也推进 epoch，用来立刻撤掉气泡）。
//! - **D3（2026-11-25）**：这些事实从 `FrontendEventHub` 订阅获得，不再由
//!   核心 `emit` 闭包直接调本模块。核心只允许「对外 emit + Mod 事件桥」
//!   两个扇出点；窗侧走通用前端能力，与其它 Mod 同一条通路。

// 非 Windows：宿主出口与窗线程通道都不装配，纯映射函数仍供单测使用。
#![cfg_attr(not(windows), allow(dead_code))]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};

// D3（2026-11-25）：窗侧不再直接读 `AppEvent`（宿主的对话事件枚举）——
// 改吃通用前端能力 `FrontendEvents` 的事实流，依赖方向只剩「Mod → 契约层」。
// S4：口型电平同样改为读宿主能力 `ModPlayback`，不再持 cpal 快照。
use live2d_ai_mod_system::{FrontendEventHub, FrontendEventReceiver};

/// 从 supervisor 送进窗线程的事实。只有这三种，气泡不需要别的。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PetEvent {
    /// 这一句**已经交给语音合成**的上台词（整块替换，不是增量）。
    /// 右键菜单的「AI 回复」开关管它。
    Sentence(String),
    /// 用户刚说的那句（网页里发的 / ASR 识别出来的）。
    /// 右键菜单的「输入消息」开关管它；两块气泡、会话框都读这一路。
    UserLine(String),
    /// 这句 PCM 在 cpal 里开始播。
    VoiceStarted,
    /// 这句播完 / 被 `/stop` 打断 / 声卡排空。
    VoiceEnded,
}

/// `None` = 宠物窗没开（此时连 `Sender` 都不存在）。
static EVENT_TX: Mutex<Option<mpsc::Sender<PetEvent>>> = Mutex::new(None);
/// 正在播自己的声音：按住说话在这段时间不听（与 Flutter
/// `suspendForPlayback` 同一条理由，避免把喇叭录回去）。
static PLAYING: AtomicBool = AtomicBool::new(false);
/// 宿主注入的通用前端事件 hub（D3，2026-11-25）。
///
/// 窗侧从它订阅事实流，**不再**由 supervisor 的 `emit` 闭包直连本模块。
/// 与 [`HOST`] 同款：可替换，最新一次生效（动态装配/热重载后会重装）。
static FRONTEND_HUB: Mutex<Option<Arc<FrontendEventHub>>> = Mutex::new(None);

/// 宿主注入前端事件 hub（`cli_entry` 装配时调；可重复，最新一次生效）。
pub fn install_frontend_hub(hub: Arc<FrontendEventHub>) {
    match FRONTEND_HUB.lock() {
        Ok(mut g) => *g = Some(hub),
        Err(poisoned) => *poisoned.into_inner() = Some(hub),
    }
}

/// 窗线程订阅前端事件：返回可轮询的接收端（窗没开就没人订阅 = 不积累队列）。
///
/// 容量取 256：气泡只关心最近若干句；溢出后 `FrontendEventItem::Overflow`
/// 会如实告知，调用方按快照 resync（与 `FrontendEvents` 契约一致）。
pub fn subscribe_frontend() -> Option<FrontendEventReceiver> {
    FRONTEND_HUB
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|hub| hub.subscribe(256)))
}

/// 非空文本 → 宿主 say 出口（热槽 / 导演 / 逐句合成照旧在这一轮里）。
/// 没装（纯控制平面 / 能力不可用）时返回 false，调用方只记日志。
pub fn say(text: &str) -> bool {
    super::caps::say(text)
}

/// 宿主是否配置了 ASR 能力（**不看密钥明文**——密钥留在宿主）。
///
/// 迁移前这里返回 `[asr].api_key_env` 的**值**，于是 Mod 侧持有一份密钥；
/// 现在只问「能力可用吗」，够按住说话判断要不要开麦。
pub fn asr_available() -> bool {
    super::caps::get().speech.enabled()
}

pub fn is_playing() -> bool {
    PLAYING.load(Ordering::SeqCst)
}

/// 口型电平：读宿主能力 `ModPlayback`（**不再持 cpal 快照**）。
///
/// 迁移前这里读一个 `MouthSnapshot`（宿主 cpal facade 装进来的实际输出 RMS）。
/// 现在宿主把它包成 `ModPlayback`：
///
/// - `playback_active` = 宿主侧是否有音频在播（替代原来的 `is_playing()` 主判据）；
/// - `mouth_level` = 真实输出电平 ∈ [0,1]；**`None` 表示没有可读的真实输出**
///   （browser 输出 / 无声卡 / cpal 失败）——按契约必须当 0 处理，**不得**用
///   布尔伪造电平（`capabilities.rs:30-32` 的红线原文）。
fn mouth_open() -> f32 {
    let reading = super::caps::get().playback.read();
    if !reading.playback_active || !is_playing() {
        return 0.0;
    }
    reading.mouth_level.map_or(0.0, mouth_open_from_rms)
}

/// 与 `l2d-wasm-demo/src/mouth.rs` 同一标定：-36..-6 dBFS → 0..1。
fn mouth_open_from_rms(level: f32) -> f32 {
    if !level.is_finite() || level <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * level.min(1.0).log10();
    ((db + 36.0) / 30.0).clamp(0.0, 1.0)
}

/// 原生渲染唯一口型入口：先写实际输出 RMS 的映射值，再推进 renderer。
///
/// **跨平台**（S-Linux）：它只读写 `OffscreenRenderer` 与 `ModPlayback` 读数，
/// 没有任何 Win32 调用。原先挂 `#[cfg(windows)]` 只是因为当时只有 Windows 帧循环，
/// 去掉门禁让 Linux 帧循环复用同一份实现——口型映射绝不能两边各写一份。
pub fn update_renderer(
    renderer: &mut l2d::renderer::OffscreenRenderer,
) -> Result<(), l2d::renderer::RenderError> {
    renderer.core().set_mouth_open(mouth_open());
    renderer.update(l2d::renderer::FIXED_DT_60HZ)
}

/// `FrontendEvent`（hub 通道）→ 宠物窗事实。
///
/// **D3（2026-11-25）起窗只吃这条路**：核心 `emit` 闭包不再直接调本模块
///（那里只允许「对外 emit + Mod 事件桥」两个扇出点）。窗代码消费的是
/// 通用前端能力 `FrontendEvents`，与其它 Mod 同一条通路。
///
/// 语义：`Sentence` 来自已交给合成的那一句、`UserLine` 来自本轮用户输入、
/// `VoiceStarted` 来自开嗓；`VoiceEnded`/`NewEpoch` 都收口成 `VoiceEnded`
///（`/stop` 打断也要撤气泡）。思考 / cue / 失败兜底都不进这扇窗。
pub fn map_frontend_event(event: &live2d_ai_mod_system::FrontendEvent) -> Option<PetEvent> {
    use live2d_ai_mod_system::FrontendEventKind;
    match &event.kind {
        FrontendEventKind::Sentence { text } => Some(PetEvent::Sentence(text.clone())),
        FrontendEventKind::ReplyProgress { .. } => None,
        FrontendEventKind::UserLine { text } => Some(PetEvent::UserLine(text.clone())),
        FrontendEventKind::VoiceStarted => Some(PetEvent::VoiceStarted),
        FrontendEventKind::VoiceEnded | FrontendEventKind::NewEpoch => Some(PetEvent::VoiceEnded),
    }
}

/// 把一条前端事件投给「已经开着的宠物窗」；窗没开时是 no-op。
///
/// 由窗线程自己的订阅泵调用（见 `companion.rs`），**不再**由 supervisor 的
/// `emit` 闭包调用。
pub fn publish_frontend_event(event: &live2d_ai_mod_system::FrontendEvent) {
    let Some(mapped) = map_frontend_event(event) else {
        return;
    };
    match &mapped {
        PetEvent::VoiceStarted => PLAYING.store(true, Ordering::SeqCst),
        PetEvent::VoiceEnded => PLAYING.store(false, Ordering::SeqCst),
        PetEvent::Sentence(_) | PetEvent::UserLine(_) => {}
    }
    publish(mapped);
}

/// 只往「已经开着的宠物窗」投；满 / 无窗 / 毒锁一律静默丢弃（旁路纪律）。
pub fn publish(event: PetEvent) {
    if let Ok(guard) = EVENT_TX.lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.send(event);
    }
}

/// 窗线程建窗成功后调：此刻才分配通道。返回接收端，由窗线程每帧抽干。
pub fn open_events() -> mpsc::Receiver<PetEvent> {
    let (tx, rx) = mpsc::channel();
    match EVENT_TX.lock() {
        Ok(mut guard) => *guard = Some(tx),
        Err(poisoned) => *poisoned.into_inner() = Some(tx),
    }
    rx
}

/// 窗关掉时撤掉通道，之后的 `publish` 重新变回 no-op。
pub fn close_events() {
    match EVENT_TX.lock() {
        Ok(mut guard) => *guard = None,
        Err(poisoned) => *poisoned.into_inner() = None,
    }
    PLAYING.store(false, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;
    use live2d_ai_mod_system::{FrontendEvent, FrontendEventKind};

    fn fact(kind: FrontendEventKind) -> FrontendEvent {
        FrontendEvent {
            seq: 1,
            epoch: 7,
            session: None,
            turn: None,
            kind,
        }
    }

    #[test]
    fn only_the_voiced_sentence_and_voice_edges_reach_the_pet_window() {
        assert_eq!(
            map_frontend_event(&fact(FrontendEventKind::Sentence {
                text: "今天想聊点什么".to_string()
            })),
            Some(PetEvent::Sentence("今天想聊点什么".to_string()))
        );
        assert_eq!(
            map_frontend_event(&fact(FrontendEventKind::VoiceStarted)),
            Some(PetEvent::VoiceStarted)
        );
        assert_eq!(
            map_frontend_event(&fact(FrontendEventKind::VoiceEnded)),
            Some(PetEvent::VoiceEnded)
        );
        // /stop 推进 epoch；用它兜住「播到一半被打断」也要撤气泡。
        assert_eq!(
            map_frontend_event(&fact(FrontendEventKind::NewEpoch)),
            Some(PetEvent::VoiceEnded)
        );
    }

    #[test]
    fn user_line_feeds_the_input_bubble() {
        assert_eq!(
            map_frontend_event(&fact(FrontendEventKind::UserLine {
                text: "用户说的".to_string()
            })),
            Some(PetEvent::UserLine("用户说的".to_string()))
        );
    }

    /// 窗没开时 `publish` 不得 panic（这条通道本身也不该被分配）。
    #[test]
    fn publish_without_an_open_window_is_a_noop() {
        publish(PetEvent::Sentence("没人收".to_string()));
        publish(PetEvent::UserLine("没人听".to_string()));
        publish(PetEvent::VoiceStarted);
        publish(PetEvent::VoiceEnded);
        assert!(!is_playing(), "窗没开时不应留下播放态");
    }

    /// 迁移差异（S4）：原 `install_host` 的「可替换、最新一次生效」语义
    /// 现在由 `caps::install_say` 承担；**ASR 密钥不再经过这里**——
    /// 密钥留在宿主，本侧只问 `speech.enabled()`。
    #[test]
    fn say_goes_through_the_injected_caps_and_reports_false_without_one() {
        assert!(!say("没有出口"), "没注入 say 出口 → false");
        assert!(!asr_available(), "没注入识别能力 → 不可用");

        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_for_fn = Arc::clone(&hits);
        super::super::caps::install_say(Arc::new(move |text: String| {
            assert_eq!(text, "宠物窗说的话");
            hits_for_fn.fetch_add(1, Ordering::SeqCst);
            true
        }));
        assert!(say("宠物窗说的话"), "注入后 say 可用");
        assert_eq!(hits.load(Ordering::SeqCst), 1, "闭包真的被调用");
    }

    /// 没有可用输出电平 ⇒ 嘴闭着。这条替代了原来读 cpal 快照的写法：
    /// 现在 `ModPlayback` 的 `mouth_level == None` 是**能力缺省**，不是「电平 0」，
    /// 按契约两者都要映射成 0（`capabilities.rs:30-32`）。
    #[test]
    fn missing_playback_capability_keeps_the_mouth_closed() {
        assert_eq!(mouth_open(), 0.0, "没有能力 → 没有电平 → 嘴闭");
    }

    #[test]
    fn rms_mapping_covers_calibration_boundaries_and_bad_input() {
        let floor = 10.0_f32.powf(-36.0 / 20.0);
        let ceiling = 10.0_f32.powf(-6.0 / 20.0);
        let midpoint = 10.0_f32.powf(-21.0 / 20.0);
        assert_eq!(mouth_open_from_rms(floor / 2.0), 0.0);
        assert!(mouth_open_from_rms(floor).abs() < 1e-6);
        assert!((mouth_open_from_rms(midpoint) - 0.5).abs() < 1e-5);
        assert_eq!(mouth_open_from_rms(ceiling), 1.0);
        assert_eq!(mouth_open_from_rms(1.0), 1.0);
        for silent in [0.0, -0.5, f32::NAN, f32::INFINITY] {
            assert_eq!(mouth_open_from_rms(silent), 0.0);
        }
    }
}
