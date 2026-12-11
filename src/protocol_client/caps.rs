//! 协议 2 的五项能力映射（S6）：mod-system 能力构造器的**后端**在这里。
//!
//! 宿主时代 `pet::caps` 接的是进程内能力句柄；进程包里同一批句柄改成接到
//! HTTP 调用上。窗子系统完全不知道协议存在——它照旧只读 `pet::caps` 的五条
//! 能力，这正是 S4 把耦合收成接缝的回报。
//!
//! 纪律（与 `capabilities.rs:30-32` 同一条）：能力缺失 / 调用失败一律**如实
//! 返回** `Ok/None/false`，不得伪造成功；401/403 由 [`super::ProtocolClient::call`]
//! 统一标记为不可恢复，主循环关窗退出 4。

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::{OwnConfigStatus, SpeechAudio, SpeechError, SpeechRequest};

use super::{CONFIG_TIMEOUT, CallError, ProtocolClient, REPORT_TIMEOUT};

impl ProtocolClient {
    pub(crate) fn shared_draft(&self, change: Option<(u64, String)>) -> Option<(u64, String)> {
        let params = change.map_or_else(
            || serde_json::json!({}),
            |(revision, text)| serde_json::json!({ "revision":revision, "text":text }),
        );
        let value = self
            .call(protocol::method::SESSION_DRAFT, params, CONFIG_TIMEOUT)
            .ok()?;
        Some((
            value.get("revision")?.as_u64()?,
            value.get("text")?.as_str()?.to_owned(),
        ))
    }

    /// 整段音频 → 宿主 `speech.recognize`（WAV / Ogg Opus base64）。
    ///
    /// 阻塞（上游 60s 级）：调用方必须在自己的 ASR 线程里调——`talk_win` 就是
    /// 这么做的。错误映射回 mod-system 的 `SpeechError`，让窗侧继续按
    /// 「没配钥匙 / 没听清」两档提示。
    pub fn speech_recognize(&self, request: SpeechRequest) -> Result<String, SpeechError> {
        let kind = match request.audio_kind {
            SpeechAudio::Wav => "wav",
            SpeechAudio::OggOpus => "ogg",
        };
        let bytes = request.audio.len();
        tracing::info!(target: "desk_pet", bytes, kind, "调用宿主 speech.recognize");
        let params = serde_json::json!({
            "audio_base64": protocol::base64_encode(&request.audio),
            "kind": kind,
        });
        match self.call(
            protocol::method::SPEECH_RECOGNIZE,
            params,
            super::SPEECH_TIMEOUT,
        ) {
            Ok(result) => {
                let text = result
                    .get("text")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .trim()
                    .to_string();
                tracing::info!(
                    target: "desk_pet",
                    chars = text.chars().count(),
                    "speech.recognize 成功"
                );
                Ok(text)
            }
            Err(error) => {
                let speech = speech_error_from(&error);
                tracing::warn!(
                    target: "desk_pet",
                    code = speech.code(),
                    detail = ?error,
                    "speech.recognize 失败"
                );
                Err(speech)
            }
        }
    }

    /// 提交一笔 `mods.desk-pet.config` 字段 patch（宿主单写者合并 + 原子写盘）。
    ///
    /// 同步等宿主的终态（DESIGN §2.5：≤2s）。返回 `Some(seq)` 才算已受理；
    /// 失败如实 `None`（菜单 / 换肤路径会记 warn，不静默）。
    pub fn config_patch(&self, patch: serde_json::Value) -> Option<u64> {
        let params = serde_json::json!({ "patch": patch });
        match self.call(protocol::method::CONFIG_PATCH, params, CONFIG_TIMEOUT) {
            Ok(result) => {
                let Some(seq) = result.get("seq").and_then(serde_json::Value::as_u64) else {
                    let message = format!("config.patch 响应缺少 seq：{result}");
                    tracing::warn!(target: "desk_pet", %message, "配置写回被拒");
                    self.inner.state.record_config_error(message);
                    return None;
                };
                let confirmed = result
                    .get("confirmed_version")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(seq);
                self.inner.state.record_config_ok(confirmed);
                tracing::info!(target: "desk_pet", seq, confirmed, "config.patch 已落盘");
                Some(seq)
            }
            Err(error) => {
                self.inner.state.record_config_error(format!("{error:?}"));
                tracing::warn!(target: "desk_pet", ?error, "config.patch 失败（本次配置未写盘）");
                None
            }
        }
    }

    /// 宿主侧写回状态（mod-system `ModOwnConfig::status` 的后端）。
    ///
    /// `pending` 恒 0：这里的 `submit` 是同步等终态的，返回时已落定。
    pub fn config_status(&self) -> OwnConfigStatus {
        let (confirmed_version, last_error) = self.inner.state.config_progress();
        OwnConfigStatus {
            pending: 0,
            confirmed_version,
            last_error,
        }
    }

    /// 请宿主打开原生会话（与 Flutter 启动器同一动作）；返回实际打开的 URL。
    ///
    /// `None` = 不可用 / 被拒 / 没打开——调用方只记日志，不假装成功。
    pub fn open_session(&self) -> Option<String> {
        match self.call(
            protocol::method::APP_OPEN_SESSION,
            serde_json::json!({}),
            REPORT_TIMEOUT,
        ) {
            Ok(result) => {
                let opened = result
                    .get("opened")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                let url = result
                    .get("url")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string);
                tracing::info!(target: "desk_pet", opened, url = ?url, "app.open_session 返回");
                if opened { url } else { None }
            }
            Err(error) => {
                tracing::warn!(target: "desk_pet", ?error, "app.open_session 失败");
                None
            }
        }
    }

    /// 「说一句话」→ 宿主 `session.say`（走宿主 supervisor，不新开 TTS 链路）。
    pub fn say(&self, text: &str) -> bool {
        let params = serde_json::json!({ "text": text });
        match self.call(protocol::method::SESSION_SAY, params, REPORT_TIMEOUT) {
            Ok(result) => {
                let accepted = result
                    .get("accepted")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                tracing::info!(target: "desk_pet", accepted, "session.say 返回");
                accepted
            }
            Err(error) => {
                tracing::warn!(target: "desk_pet", ?error, "session.say 失败");
                false
            }
        }
    }

    /// 补一次权威前端快照（`event.snapshot`）：窗口刚开时用它对齐发声态。
    ///
    /// 正常增量由 WS 推；这条只在「窗开得比 WS 快照晚」时补，避免宿主正在
    /// 说话而我们没收到 `VoiceStarted`（气泡/口型会一直静默）。
    pub fn resync_frontend(&self) -> bool {
        match self.call(
            protocol::method::EVENT_SNAPSHOT,
            serde_json::json!({}),
            REPORT_TIMEOUT,
        ) {
            Ok(result) => match serde_json::from_value::<protocol::FrontendSnapshotInfo>(result) {
                Ok(snapshot) => {
                    tracing::info!(target: "desk_pet", "窗已开，用 event.snapshot 校准前端态");
                    self.inner
                        .state
                        .adopt_snapshot(&self.inner.hub, snapshot, true);
                    true
                }
                Err(error) => {
                    tracing::warn!(target: "desk_pet", %error, "event.snapshot 响应解析失败");
                    false
                }
            },
            Err(error) => {
                tracing::warn!(target: "desk_pet", ?error, "event.snapshot 失败");
                false
            }
        }
    }
}

/// `CallError` → mod-system `SpeechError`（DESIGN §2.5：message 前缀给稳定码）。
fn speech_error_from(error: &CallError) -> SpeechError {
    match error {
        CallError::Declined { code, message } => speech_error_from_declined(code, message),
        CallError::Timeout | CallError::Unreachable(_) => SpeechError::Unreachable,
        CallError::Protocol(_) => SpeechError::Upstream {
            code: "asr_protocol_error".to_string(),
        },
    }
}

/// 把宿主 `speech_failed` 的 message 前缀映射回稳定 `SpeechError`。
///
/// 前缀约定见协议 crate：`asr_unconfigured` / `asr_invalid_input` /
/// `asr_too_large` / `asr_too_long` / `asr_upstream_error` /
/// `asr_upstream_unreachable`。`capability_unavailable`（宿主没注入能力）
/// 归到 `Unconfigured`：对用户就是「没配钥匙/没能力」这一档。
fn speech_error_from_declined(code: &str, message: &str) -> SpeechError {
    if code == protocol::error_code::CAPABILITY_UNAVAILABLE {
        return SpeechError::Unconfigured;
    }
    if code != protocol::error_code::SPEECH_FAILED {
        return SpeechError::Upstream {
            code: code.to_string(),
        };
    }
    let stable = message
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .find(|token| token.starts_with("asr_"))
        .unwrap_or("asr_upstream_error");
    match stable {
        "asr_unconfigured" => SpeechError::Unconfigured,
        "asr_invalid_input" => SpeechError::InvalidInput,
        "asr_too_large" => SpeechError::TooLarge,
        "asr_too_long" => SpeechError::TooLong,
        "asr_upstream_unreachable" => SpeechError::Unreachable,
        other => SpeechError::Upstream {
            code: upstream_detail(message, other),
        },
    }
}

/// 细码：`asr_upstream_401` 这种比笼统 `asr_upstream_error` 更有用；
/// message 里没有细码时退回稳定族名。
fn upstream_detail(message: &str, fallback: &str) -> String {
    message
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .find(|token| token.starts_with("asr_upstream_") && *token != "asr_upstream_error")
        .unwrap_or(fallback)
        .to_string()
}
