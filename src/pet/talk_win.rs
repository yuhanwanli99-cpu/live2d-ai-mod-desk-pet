//! Windows：cpal 输入流 + ASR worker + 全局按住状态。
//!
//! **S4 迁移差异**：识别不再自己读密钥、自己发 HTTP，而是把整段 WAV 交给
//! 宿主能力 [`live2d_ai_mod_system::ModSpeechRecognizer`]——密钥 / 上游 URL /
//! 超时全留宿主，本 crate 拿不到明文。这也是本 crate 能去掉
//! `live2d-ai-runtime` 依赖的原因。
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use live2d_ai_mod_system::{SpeechAudio, SpeechRequest};

// `super` = `talk`（本文件由 talk.rs 以 #[path] 挂为 `platform`）：
// 于是 `super::*` 拿到 HoldState / Notice / encode_wav / 各种常量。
use super::super::bridge;
use super::super::menu_state::{self, VoiceMode};
use super::*;

/// 「常开」档：一句说完的静音判据 / 开麦失败后的重试冷却。
const ALWAYS_SILENCE: Duration = Duration::from_millis(700);
const MIC_RETRY_COOLDOWN: Duration = Duration::from_secs(5);
/// 16 位样本里超过这个绝对值算「有声音」（约 -34 dB）。
const VOICE_THRESHOLD: i16 = 600;

struct Gate {
    hold: HoldState,
    recorder: Option<Recorder>,
    /// 「常开」档那一路持续开着的麦（与按住那一路互斥）。
    always: Option<Recorder>,
    /// 常开开麦失败后的冷却，避免每帧重试刷日志。
    mic_cooldown: Option<Instant>,
    /// 这次按住因为没钥匙而没开麦，松手要写明原因。
    no_key: bool,
}

impl Gate {
    const fn new() -> Self {
        Self {
            hold: HoldState::new(),
            recorder: None,
            always: None,
            mic_cooldown: None,
            no_key: false,
        }
    }
}

static GATE: Mutex<Gate> = Mutex::new(Gate::new());
static ASR_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

pub fn activity() -> Option<&'static str> {
    if with_gate(|g| g.recorder.is_some() || g.always.is_some()) {
        Some("正在听")
    } else if ASR_COUNT.load(std::sync::atomic::Ordering::Relaxed) != 0 {
        Some("正在识别")
    } else {
        None
    }
}

struct AsrTask;

impl AsrTask {
    fn begin() -> Self {
        ASR_COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self
    }
}

impl Drop for AsrTask {
    fn drop(&mut self) {
        ASR_COUNT.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }
}

static NOTICES: Mutex<Vec<(usize, Notice)>> = Mutex::new(Vec::new());

fn with_gate<R>(f: impl FnOnce(&mut Gate) -> R) -> R {
    match GATE.lock() {
        Ok(mut g) => f(&mut g),
        Err(poisoned) => f(&mut poisoned.into_inner()),
    }
}

fn push_notice(text: &'static str, ttl: Duration) {
    push_notice_for(super::super::runtime::generation(), text, ttl);
}

fn push_notice_for(generation: usize, text: &'static str, ttl: Duration) {
    if let Ok(mut q) = NOTICES.lock() {
        if q.len() == 32 {
            q.remove(0);
        }
        q.push((generation, Notice { text, ttl }));
    }
}

fn drain_notices() -> Vec<Notice> {
    let generation = super::super::runtime::generation();
    let mut queue = NOTICES.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::take(&mut *queue)
        .into_iter()
        .filter_map(|(tag, notice)| (tag == generation).then_some(notice))
        .collect()
}

pub fn shutdown() {
    let old = with_gate(|gate| std::mem::replace(gate, Gate::new()));
    drop(old);
    drain_notices();
}

/// 选择输入配置：优先 16 kHz（ASR 原生格式），否则用设备默认/可用的
/// I16/F32 采样率，松手时由 resample_linear 统一到 16 kHz。
fn select_input_config(device: &cpal::Device) -> Result<cpal::SupportedStreamConfig, String> {
    use cpal::traits::DeviceTrait;
    let usable = |range: &cpal::SupportedStreamConfigRange| {
        matches!(
            range.sample_format(),
            cpal::SampleFormat::I16 | cpal::SampleFormat::F32
        )
    };
    let mut fallback: Option<cpal::SupportedStreamConfigRange> = None;
    if let Ok(ranges) = device.supported_input_configs() {
        for range in ranges {
            if !usable(&range) {
                continue;
            }
            if range.min_sample_rate() <= SAMPLE_RATE && SAMPLE_RATE <= range.max_sample_rate() {
                return Ok(range.with_sample_rate(SAMPLE_RATE));
            }
            if fallback.is_none() {
                fallback = Some(range);
            }
        }
    }
    if let Ok(default) = device.default_input_config()
        && matches!(
            default.sample_format(),
            cpal::SampleFormat::I16 | cpal::SampleFormat::F32
        )
    {
        return Ok(default);
    }
    fallback
        .map(|range| {
            let max = range.max_sample_rate();
            range.with_sample_rate(max)
        })
        .ok_or_else(|| "麦克风没有可用的 I16/F32 输入配置".to_string())
}

/// 一次录音：cpal 输入流活在一个专门的线程里，`Stream` 一 drop 就停麦。
struct Recorder {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<i16>>>,
    thread: Option<JoinHandle<()>>,
    /// 最后一个「有声音」样本的时刻（常开档的简易 VAD）。
    last_voice: Arc<Mutex<Option<Instant>>>,
    /// 这一段里是否真的听到过声音（全静音段不送识别）。
    voice_seen: Arc<AtomicBool>,
    /// 采集端实际采样率（WASAPI 常为 48 kHz；16k 端点时为 16k）。
    source_rate: u32,
    /// 按源采样率计的 120 秒样本上限。
    max_samples: usize,
}

impl Recorder {
    fn start() -> Result<Self, String> {
        use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
        let host = cpal::default_host();
        let device = host
            .default_input_device()
            .ok_or_else(|| "没有默认麦克风".to_string())?;
        // 16 kHz 是上游 ASR 的期望格式；但 WASAPI/APO 端点（如 Realtek 麦克风
        // 阵列）经常只暴露 48 kHz 共享格式。优先拿 16 kHz；拿不到就按设备
        // 支持的采样率采集，松手前再线性重采样到 16 kHz——不能因为端点不
        // 支持 16 kHz 就让「按住说话」整条路径失效。
        let chosen = select_input_config(&device)?;
        let source_rate = chosen.sample_rate();
        let (format, config) = (chosen.sample_format(), chosen.config());
        let channels = usize::from(config.channels).max(1);
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::<i16>::new()));
        let last_voice = Arc::new(Mutex::new(None::<Instant>));
        let voice_seen = Arc::new(AtomicBool::new(false));
        let max_samples = source_rate as usize * MAX_RECORD_SECS as usize;
        tracing::info!(
            target: "desk_pet",
            source_rate,
            target_rate = SAMPLE_RATE,
            channels,
            "麦克风输入流配置"
        );
        // StreamConfig 是 Copy：两条分支各拿一份；device 被移进这个
        // 闭包，输入流连同回调一起只活在本函数起的那个线程里。
        let capture = {
            let samples = Arc::clone(&samples);
            let last_voice = Arc::clone(&last_voice);
            let voice_seen = Arc::clone(&voice_seen);
            move || -> Result<cpal::Stream, String> {
                match format {
                    cpal::SampleFormat::I16 => device
                        .build_input_stream::<i16, _, _>(
                            config,
                            {
                                let samples = Arc::clone(&samples);
                                let last_voice = Arc::clone(&last_voice);
                                let voice_seen = Arc::clone(&voice_seen);
                                move |data: &[i16], _| {
                                    push_samples(
                                        &samples,
                                        data.iter().step_by(channels).copied(),
                                        &last_voice,
                                        &voice_seen,
                                        max_samples,
                                    )
                                }
                            },
                            |e| tracing::warn!(target: "desk_pet", error = %e, "麦克风回调错误"),
                            None,
                        )
                        .map_err(|e| e.to_string()),
                    cpal::SampleFormat::F32 => device
                        .build_input_stream::<f32, _, _>(
                            config,
                            {
                                let samples = Arc::clone(&samples);
                                let last_voice = Arc::clone(&last_voice);
                                let voice_seen = Arc::clone(&voice_seen);
                                move |data: &[f32], _| {
                                    let converted = data
                                        .iter()
                                        .step_by(channels)
                                        .map(|&v| (v.clamp(-1.0, 1.0) * 32767.0) as i16);
                                    push_samples(
                                        &samples,
                                        converted,
                                        &last_voice,
                                        &voice_seen,
                                        max_samples,
                                    )
                                }
                            },
                            |e| tracing::warn!(target: "desk_pet", error = %e, "麦克风回调错误"),
                            None,
                        )
                        .map_err(|e| e.to_string()),
                    other => Err(format!("不支持的采样格式 {other:?}")),
                }
            }
        };
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("desk-pet-mic".to_string())
            .spawn(move || {
                match capture() {
                    Ok(stream) => {
                        if let Err(e) = stream.play() {
                            tracing::warn!(target: "desk_pet", error = %e, "麦克风启动失败");
                            push_notice(MIC_NOTICE, Duration::from_secs(2));
                            return;
                        }
                        // 流活在这个线程里；松手/拖拽把 stop 置位就退出并 drop。
                        while !thread_stop.load(Ordering::SeqCst) {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(target: "desk_pet", error = %e, "麦克风输入流创建失败");
                        push_notice(MIC_NOTICE, Duration::from_secs(2));
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            stop,
            samples,
            thread: Some(thread),
            last_voice,
            voice_seen,
            source_rate,
            max_samples,
        })
    }

    /// 录音是否已经达到 120 秒上限（按源采样率计，重采样在松手时做）。
    fn is_full(&self) -> bool {
        self.samples
            .lock()
            .map(|g| g.len() >= self.max_samples)
            .unwrap_or(false)
    }

    /// 停麦并取回样本（会 join 那个短线程，最多十几毫秒）。
    fn stop(&mut self) -> Vec<i16> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let raw = self
            .samples
            .lock()
            .map(|mut g| std::mem::take(&mut *g))
            .unwrap_or_default();
        resample_linear(&raw, self.source_rate, SAMPLE_RATE)
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

fn push_samples(
    samples: &Arc<Mutex<Vec<i16>>>,
    values: impl Iterator<Item = i16>,
    last_voice: &Arc<Mutex<Option<Instant>>>,
    voice_seen: &Arc<AtomicBool>,
    max_samples: usize,
) {
    if let Ok(mut g) = samples.lock() {
        for value in values {
            if g.len() >= max_samples {
                break;
            }
            g.push(value);
            // 简易能量 VAD：给「常开」档判断一句话说完了没有。
            if value.unsigned_abs() > VOICE_THRESHOLD as u16 {
                voice_seen.store(true, Ordering::SeqCst);
                if let Ok(mut slot) = last_voice.lock() {
                    *slot = Some(Instant::now());
                }
            }
        }
    }
}

/// 松手（或 120 秒到点）：停麦 → WAV → 后台线程调现有 ASR → `say`。
fn finish(mut recorder: Recorder) {
    let samples = recorder.stop();
    let wav = encode_wav(&samples);
    if wav.len() > MAX_WAV_BYTES {
        tracing::warn!(target: "desk_pet", bytes = wav.len(), "录音超过 8 MiB，本机丢弃不打上游");
        push_notice(EMPTY_NOTICE, Duration::from_secs(2));
        return;
    }
    // 只问「能力可用吗」，**不看密钥明文**（迁移前这里要拿到 key 字符串）。
    if !bridge::asr_available() {
        push_notice(NO_KEY_NOTICE, Duration::from_secs(3));
        return;
    }
    if bridge::is_playing() {
        return;
    }
    let generation = super::super::runtime::generation();
    let task = AsrTask::begin();
    std::thread::Builder::new()
            .name("desk-pet-asr".to_string())
            .spawn(move || {
                let _task = task;
                // 整段 WAV 交给宿主能力；本线程只等结果（阻塞 60s 级，故独立线程）。
                let request = SpeechRequest {
                    audio: wav,
                    audio_kind: SpeechAudio::Wav,
                };
                let result = super::super::caps::get().speech.recognize(request);
                if !super::super::runtime::accepts(generation) {
                    return;
                }
                match result {
                    Ok(text) => {
                        let text = text.trim();
                        if text.is_empty() {
                            push_notice_for(generation, EMPTY_NOTICE, Duration::from_secs(2));
                            return;
                        }
                        if !bridge::say(text) {
                            tracing::warn!(target: "desk_pet", "识别有文字但本轮没能送进对话（supervisor 忙或未装配）");
                        }
                    }
                    Err(error) => {
                        // 只记稳定 code 族名，不回显上游响应体（可能含 Authorization）。
                        tracing::warn!(
                            target: "desk_pet",
                            code = error.code(),
                            "宠物窗识别失败"
                        );
                        // 没配钥匙是「用户该去配置」；其余归到「没听清」更少误导。
                        let notice = if matches!(
                            error,
                            live2d_ai_mod_system::SpeechError::Unconfigured
                        ) {
                            NO_KEY_NOTICE
                        } else {
                            EMPTY_NOTICE
                        };
                        push_notice_for(generation, notice, Duration::from_secs(2));
                    }
                }
            })
            .ok();
}

/// `WM_LBUTTONDOWN`：只记账，不开麦。**只有「长按检测」档**才进按住状态机；
/// 「关闭」与「常开」档的左键只用于拖动，不录音。
pub fn on_down() {
    if menu_state::get().voice != VoiceMode::Hold {
        return;
    }
    with_gate(|g| {
        if let Some(mut old) = g.recorder.take() {
            let _ = old.stop();
        }
        g.no_key = false;
        g.hold.down(Instant::now());
    });
}

/// `WM_MOUSEMOVE`：相对按下点的位移；超过 8 像素就归拖拽。
pub fn on_move(dx: i32, dy: i32) {
    with_gate(|g| g.hold.moved(dx, dy));
}

/// `WM_LBUTTONUP` / `WM_CAPTURECHANGED`：结束这次按住。
pub fn on_up() {
    if menu_state::get().voice != VoiceMode::Hold {
        return;
    }
    let (outcome, recorder, no_key) = with_gate(|g| {
        let outcome = g.hold.up(Instant::now());
        (outcome, g.recorder.take(), std::mem::take(&mut g.no_key))
    });
    match (recorder, outcome) {
        (Some(rec), HoldOutcome::Record) => finish(rec),
        (Some(mut rec), _) => {
            let _ = rec.stop(); // 拖拽：录到的也丢掉
        }
        (None, HoldOutcome::Record) if no_key => {
            push_notice(NO_KEY_NOTICE, Duration::from_secs(3));
        }
        _ => {}
    }
}

/// 停掉「常开」那一路（切档 / 播放中 / 没钥匙），样本丢弃不送识别。
fn stop_always() {
    let rec = with_gate(|g| g.always.take());
    if let Some(mut r) = rec {
        let _ = r.stop();
    }
}

/// 「常开」档：窗在、自己没在播、有钥匙时持续听；一句静音结束就送识别，
/// 下一帧自动重开下一段。没配钥匙时**只把档位选上，不开麦、不打上游**。
fn always_tick(now: Instant) {
    if bridge::is_playing() || !bridge::asr_available() {
        stop_always();
        return;
    }
    let need_start =
        with_gate(|g| g.always.is_none() && !g.mic_cooldown.is_some_and(|until| now < until));
    if need_start {
        match Recorder::start() {
            Ok(rec) => with_gate(|g| {
                g.always = Some(rec);
                g.mic_cooldown = None;
            }),
            Err(e) => {
                tracing::warn!(target: "desk_pet", error = %e, "常开开麦失败（不打上游）");
                push_notice(MIC_NOTICE, Duration::from_secs(2));
                with_gate(|g| g.mic_cooldown = Some(now + MIC_RETRY_COOLDOWN));
                return;
            }
        }
    }
    let due = with_gate(|g| {
        let Some(rec) = g.always.as_ref() else {
            return false;
        };
        if !rec.voice_seen.load(Ordering::SeqCst) {
            return false; // 全静音段不送识别
        }
        let full = rec.is_full();
        let silence = rec
            .last_voice
            .lock()
            .ok()
            .and_then(|slot| *slot)
            .is_some_and(|t| now.saturating_duration_since(t) >= ALWAYS_SILENCE);
        full || silence
    });
    if due {
        let rec = with_gate(|g| g.always.take());
        if let Some(r) = rec {
            finish(r); // 下一帧自动重开下一段
        }
    }
}

/// 每帧一次：按档位分派、到 300 ms 判定、120 秒自动松手、播放中停听、收提示。
pub fn poll() -> Vec<Notice> {
    let now = Instant::now();
    let mode = menu_state::get().voice;
    if mode != VoiceMode::Always {
        stop_always();
    }
    if mode != VoiceMode::Hold {
        with_gate(|g| {
            g.hold.cancel();
            g.no_key = false;
        });
    }
    if mode == VoiceMode::Off {
        return drain_notices();
    }
    let should_start = with_gate(|g| g.hold.should_start(now));
    if should_start && super::super::hit::begin_recording(now) {
        if bridge::is_playing() {
            with_gate(|g| g.hold.cancel());
        } else if !bridge::asr_available() {
            with_gate(|g| {
                g.no_key = true;
                g.hold.mark_no_record();
            });
        } else {
            match Recorder::start() {
                Ok(rec) => with_gate(|g| {
                    g.recorder = Some(rec);
                    g.hold.mark_recording(now);
                }),
                Err(e) => {
                    tracing::warn!(target: "desk_pet", error = %e, "开麦失败（不打上游）");
                    push_notice(MIC_NOTICE, Duration::from_secs(2));
                    with_gate(|g| g.hold.cancel());
                }
            }
        }
    }
    // 播自己的声音时不听：出声开始后把已开的麦撤掉。
    if bridge::is_playing() {
        let rec = with_gate(|g| {
            let rec = g.recorder.take();
            if g.hold.is_recording() {
                g.hold.cancel();
            }
            rec
        });
        if let Some(mut r) = rec {
            let _ = r.stop();
        }
    }
    if with_gate(|g| g.hold.auto_stop_due(now)) {
        let rec = with_gate(|g| g.recorder.take());
        if let Some(r) = rec {
            finish(r);
        }
        with_gate(|g| g.hold.cancel());
        tracing::info!(target: "desk_pet", "按住说话到 120 秒上限，自动松手");
    }
    if with_gate(|g| g.hold.is_drag()) {
        let rec = with_gate(|g| g.recorder.take());
        if let Some(mut r) = rec {
            let _ = r.stop();
        }
    }
    if mode == VoiceMode::Always {
        always_tick(now);
    }
    drain_notices()
}
