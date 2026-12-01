use super::*;

fn at(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

#[test]
fn hold_over_300ms_without_movement_starts_recording() {
    let mut hold = HoldState::new();
    let t0 = at(0);
    hold.down(t0);
    assert!(!hold.should_start(t0 + Duration::from_millis(299)));
    assert!(hold.should_start(t0 + Duration::from_millis(300)));
    hold.moved(3, 5); // 阈值内的手抖
    assert!(hold.should_start(t0 + Duration::from_millis(301)));
    hold.mark_recording(t0 + Duration::from_millis(301));
    assert!(hold.is_recording());
    assert_eq!(
        hold.up(t0 + Duration::from_millis(900)),
        HoldOutcome::Record
    );
}

#[test]
fn movement_over_8px_is_drag_not_recording() {
    let mut hold = HoldState::new();
    let t0 = at(0);
    hold.down(t0);
    hold.moved(9, 0);
    assert!(hold.is_drag());
    assert!(!hold.should_start(t0 + Duration::from_secs(1)));
    assert_eq!(hold.up(t0 + Duration::from_secs(1)), HoldOutcome::Drag);
}

#[test]
fn short_press_does_not_record() {
    let mut hold = HoldState::new();
    let t0 = at(0);
    hold.down(t0);
    assert_eq!(
        hold.up(t0 + Duration::from_millis(120)),
        HoldOutcome::TooShort
    );
}

#[test]
fn recording_auto_releases_at_120_seconds() {
    let mut hold = HoldState::new();
    let t0 = at(0);
    hold.down(t0);
    hold.mark_recording(t0 + Duration::from_millis(300));
    assert!(!hold.auto_stop_due(t0 + Duration::from_secs(119)));
    assert!(hold.auto_stop_due(t0 + Duration::from_secs(300) + Duration::from_secs(120)));
}

/// **没配 ASR 钥匙时不打上游**：决策层绝不返回 Transcribe。
#[test]
fn no_asr_key_never_calls_upstream() {
    assert_eq!(
        plan_asr(None, false, HoldOutcome::Record),
        AsrPlan::Notice(NO_KEY_NOTICE, Duration::from_secs(3))
    );
    assert_eq!(
        plan_asr(Some("   "), false, HoldOutcome::Record),
        AsrPlan::Notice(NO_KEY_NOTICE, Duration::from_secs(3))
    );
    assert_eq!(plan_asr(None, false, HoldOutcome::Drag), AsrPlan::Skip);
    assert_eq!(plan_asr(None, false, HoldOutcome::TooShort), AsrPlan::Skip);
    assert_eq!(
        plan_asr(Some("k"), true, HoldOutcome::Record),
        AsrPlan::Skip
    );
    assert_eq!(
        plan_asr(Some("k"), false, HoldOutcome::Record),
        AsrPlan::Transcribe("k".to_string())
    );
}

/// 从 RIFF 头自算时长（毫秒）。
///
/// S2 迁移差异：原宿主这条断言借 `live2d_ai_runtime::asr::wav_duration_ms`
/// 验证「宿主解析器读得出时长」。本 crate **不依赖 runtime**（S4 起识别走宿主
/// 能力 `ModSpeechRecognizer`，音频字节直接交给能力），所以这里按 RIFF 规范
/// 自己算一遍——判据不弱：byteRate 与 data 长度必须自洽，否则算不出 1000 ms。
fn wav_duration_ms(wav: &[u8]) -> Option<u64> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let byte_rate = u32::from_le_bytes([wav[28], wav[29], wav[30], wav[31]]);
    let data_len = u32::from_le_bytes([wav[40], wav[41], wav[42], wav[43]]);
    if byte_rate == 0 {
        return None;
    }
    Some(u64::from(data_len) * 1000 / u64::from(byte_rate))
}

/// 16 位单声道 16 kHz WAV：头合法，时长可由 RIFF 规范算出。
#[test]
fn wav_is_16bit_mono_16khz_and_duration_is_readable() {
    let wav = encode_wav(&vec![0_i16; SAMPLE_RATE as usize]);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1, "单声道");
    assert_eq!(
        u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]),
        SAMPLE_RATE
    );
    assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), 16, "16 位");
    assert_eq!(wav_duration_ms(&wav), Some(1_000));
    assert_eq!(encode_wav(&[]).len(), 44, "空录音也有一份合法头");
}

#[test]
fn wav_over_8mib_would_be_discarded_locally() {
    // 120 秒封顶后真编一份 WAV 再量：3,840,044 字节，本机就得小于 8 MiB。
    let capped = encode_wav(&vec![0_i16; MAX_SAMPLES]);
    assert!(
        capped.len() < MAX_WAV_BYTES,
        "{} 必须小于 {MAX_WAV_BYTES}",
        capped.len()
    );
    assert_eq!(capped.len(), 44 + MAX_SAMPLES * 2);
}

#[test]
fn resample_48k_to_16k_keeps_duration_and_bounds() {
    let source: Vec<i16> = (0..480).map(|i| (i * 3 % 2000 - 1000) as i16).collect();
    let out = resample_linear(&source, 48_000, SAMPLE_RATE);
    assert_eq!(out.len(), 160, "48k 480 样本 = 10 ms = 16k 160 样本");
    assert!(out.iter().all(|v| *v > i16::MIN && *v < i16::MAX));
    assert_eq!(resample_linear(&source, 48_000, 48_000), source);
    assert!(resample_linear(&[], 48_000, SAMPLE_RATE).is_empty());
}
