//! 协议 2 客户端（S6）：启动上下文校验、握手、上报、能力调用与事件流。
//!
//! 这是独立进程桌宠与宿主之间的**唯一**网络面（DESIGN §1/§2/§4）：
//!
//! | 方向 | 通道 | 入口 |
//! | --- | --- | --- |
//! | 启动上下文 | 进程环境（宿主注入） | [`read_launch_context`] |
//! | 握手 / 就绪 / 错误 / 关窗 / 能力调用 | HTTP POST（Bearer，本机回环） | 本模块 + [`caps`] |
//! | 事件 / 播放电平 / 心跳 / 快照 / 停用 | 单向 WS | [`stream`] |
//!
//! # 线程模型
//!
//! - HTTP 是**短连接 + 阻塞**：每次能力调用现建 TcpStream、带整体超时。调用方
//!   可能在窗线程（say / config）、ASR 线程（speech）或主线程（hello / ready），
//!   所以 `ProtocolClient` 必须 `Clone + Send + Sync`，内部只持 `Arc` 与短锁。
//! - WS 只有一条线程，由 [`ProtocolClient::start_stream`] 拉起、
//!   [`ProtocolClient::stop_stream`] 有界停止；状态经 `stream::SharedState`
//!   与能力闭包共享。
//!
//! # 为什么不自动重试 HTTP
//!
//! 能力调用必须**立刻给出诚实结果**（识别失败 / 保存失败不能拖 30 秒）。重试是
//! 用户动作或事件流续接的事：WS 断了会带 `after=last_seq` 重连（不丢增量），
//! 而一次性 HTTP 失败如实返回错误码。
//!
//! # 红线
//!
//! - 令牌只进 `Authorization` 头：错误文案、日志、失败行里**不得**出现；
//! - 只连 loopback：宿主注入的地址不是本机回环就拒绝启动（不把令牌发出去）；
//! - 不读密钥、不直连 LLM/TTS/ASR 上游、不写 `mods.json`（DESIGN §4 末条）。

mod caps;
mod http;
mod launch;
mod state;
mod stream;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_ws;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::FrontendEventHub;

pub use launch::{LaunchError, read_launch_context};

pub use state::{Fatal, FrontendState};

/// 协议端点（DESIGN §2，路径逐字冻结）。
const HELLO_PATH: &str = "/api/v1/mod-runtime/hello";
const READY_PATH: &str = "/api/v1/mod-runtime/ready";
const ERROR_PATH: &str = "/api/v1/mod-runtime/error";
const CLOSE_PATH: &str = "/api/v1/mod-runtime/close";
const CALL_PATH: &str = "/api/v1/mod-runtime/call";
/// 事件流端点（[`stream`] 用）。
pub(super) const EVENTS_PATH: &str = "/api/v1/mod-runtime/events";

/// 建连上限（[`stream`] 重连也用它）。
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// 握手 / 就绪 / 错误 / 关窗 / 一般能力调用的超时。
const REPORT_TIMEOUT: Duration = Duration::from_secs(5);
/// 语音识别：宿主上游 60s 级超时，这里留余量（DESIGN §2.5）。
const SPEECH_TIMEOUT: Duration = Duration::from_secs(90);
/// 配置写回：宿主同步等终态 ≤2s（DESIGN §2.5），这里给 3s。
const CONFIG_TIMEOUT: Duration = Duration::from_secs(3);

/// 客户端内部共享态（`Clone` 的 `ProtocolClient` 都指向同一个）。
pub(super) struct Inner {
    pub(in crate::protocol_client) endpoint: http::Endpoint,
    pub(in crate::protocol_client) mod_id: String,
    pub(in crate::protocol_client) mod_version: String,
    pub(in crate::protocol_client) hub: Arc<FrontendEventHub>,
    pub(in crate::protocol_client) state: state::SharedState,
    next_call: AtomicU64,
    /// WS 线程句柄与「已启动」标记（start / stop 只用一次）。
    stream_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
    stream_started: std::sync::atomic::AtomicBool,
}

/// 握手 / 上报失败分类（DESIGN §4 的退出码映射依据）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    /// 连不上 / 超时 / 401 / 403：宿主不可达或令牌已失效 → 退出码 4。
    Unreachable(String),
    /// 响应形状 / 协议版本不对 → 退出码 2。
    Protocol(String),
    /// 宿主明确拒绝（409 / 其它 4xx-5xx），附稳定 code。
    Declined { code: String, message: String },
}

/// 能力调用失败分类。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    /// 连接拒绝 / 超时 / 令牌失效（401/403，此时同时标记为不可恢复）。
    Unreachable(String),
    /// 调用超时（speech 超时归到这里，由能力层映射成 SpeechError）。
    Timeout,
    /// 响应不是合法 `CallResponse`。
    Protocol(String),
    /// 宿主回应 `ok:false`（方法级失败）或非 200。
    Declined { code: String, message: String },
}

/// 协议 2 客户端。所有方法线程安全；`Clone` 只克隆 `Arc`。
#[derive(Clone)]
pub struct ProtocolClient {
    inner: Arc<Inner>,
}

impl ProtocolClient {
    /// 用启动上下文与本地前端 hub 构造（只做地址校验，不发请求）。
    pub fn new(
        context: &protocol::LaunchContext,
        hub: Arc<FrontendEventHub>,
    ) -> Result<Self, LaunchError> {
        let (host, port) = context.host_and_port().map_err(|message| LaunchError {
            code: protocol::error_code::HOST_CONTEXT_MISSING,
            message,
        })?;
        if !launch::is_loopback(&host) {
            return Err(LaunchError {
                code: protocol::error_code::HOST_CONTEXT_MISSING,
                message: format!("宿主地址 {host:?} 不是本机回环"),
            });
        }
        Ok(Self {
            inner: Arc::new(Inner {
                endpoint: http::Endpoint {
                    host,
                    port,
                    token: context.token.clone(),
                },
                mod_id: context.mod_id.clone(),
                mod_version: context.mod_version.clone(),
                hub,
                state: state::SharedState::new(),
                next_call: AtomicU64::new(0),
                stream_thread: std::sync::Mutex::new(None),
                stream_started: std::sync::atomic::AtomicBool::new(false),
            }),
        })
    }

    /// 宿主 HTTP 端口（readiness 用：窗线程等宿主就绪，这里 hello 已成功即已就绪）。
    pub fn host_port(&self) -> u16 {
        self.inner.endpoint.port
    }

    /// 本地前端态快照（排障 / 单测；见 DESIGN §4「本地状态」）。
    pub fn frontend_state(&self) -> FrontendState {
        self.inner.state.frontend_state()
    }

    /// 最新播放读数（mod-system `ModPlayback` 闭包读它）。
    pub fn playback(&self) -> live2d_ai_mod_system::PlaybackReading {
        self.inner.state.playback()
    }

    /// 不可恢复失败（宿主不可达）；一旦置位，主循环应关窗并以退出码 4 收场。
    pub fn fatal(&self) -> Option<Fatal> {
        self.inner.state.fatal()
    }

    /// 宿主下发的 shutdown 原因（`None` = 还没收到）。
    pub fn shutdown_reason(&self) -> Option<String> {
        self.inner.state.shutdown()
    }

    /// 握手：POST hello → 解析并校验 Welcome。
    pub fn hello(&self) -> Result<protocol::Welcome, HostError> {
        let hello = protocol::Hello {
            protocol: protocol::PROTOCOL_V2.to_string(),
            mod_id: self.inner.mod_id.clone(),
            mod_version: self.inner.mod_version.clone(),
            capabilities: protocol::capability::ALL
                .iter()
                .map(|capability| (*capability).to_string())
                .collect(),
            last_event_seq: 0,
            last_epoch: 0,
            window: None,
        };
        let body = serde_json::to_value(&hello)
            .map_err(|e| HostError::Protocol(format!("Hello 序列化失败：{e}")))?;
        let response = http::post_json(&self.inner.endpoint, HELLO_PATH, &body, REPORT_TIMEOUT)
            .map_err(map_http_host)?;
        match response.status {
            200 => {
                let welcome: protocol::Welcome = serde_json::from_slice(&response.body)
                    .map_err(|e| HostError::Protocol(format!("Welcome 解析失败：{e}")))?;
                if welcome.protocol != protocol::PROTOCOL_V2 {
                    return Err(HostError::Protocol(protocol::incompatible_message(
                        &welcome.protocol,
                    )));
                }
                if welcome.mod_id != self.inner.mod_id {
                    return Err(HostError::Protocol(format!(
                        "宿主把令牌绑到了 {:?}，而启动声明是 {:?}（拒绝混用实例）",
                        welcome.mod_id, self.inner.mod_id
                    )));
                }
                let missing = protocol::missing_required(&welcome.capabilities);
                if missing.is_empty() {
                    tracing::info!(
                        target: "desk_pet",
                        host_version = %welcome.host_version,
                        event_seq = welcome.event_seq,
                        epoch = welcome.epoch,
                        session = %welcome.session_id,
                        model_root = %welcome.model.root,
                        "hello 成功（协议 2）"
                    );
                } else {
                    tracing::warn!(
                        target: "desk_pet",
                        missing = ?missing,
                        "hello 成功但宿主未授予全部必需能力：按缺失项如实降级"
                    );
                }
                Ok(welcome)
            }
            401 | 403 => Err(HostError::Unreachable(format!(
                "宿主拒绝了令牌（HTTP {}：实例已停用或已换代）",
                response.status
            ))),
            409 => Err(HostError::Protocol(error_message(&response.body))),
            other => Err(HostError::Declined {
                code: format!("http_{other}"),
                message: error_message(&response.body),
            }),
        }
    }

    /// 功能就绪上报（窗口已开 + 实际可用的能力集）。
    pub fn post_ready(
        &self,
        window: protocol::WindowInfo,
        capabilities: Vec<String>,
    ) -> Result<(), HostError> {
        let report = protocol::ReadyReport {
            window,
            capabilities,
        };
        let body = serde_json::to_value(&report)
            .map_err(|e| HostError::Protocol(format!("ready 上报序列化失败：{e}")))?;
        self.post_report(READY_PATH, body, "ready")
    }

    /// 失败上报（宿主不杀进程，错误由桌宠决定是否退出）。
    pub fn post_error(&self, report: &protocol::ErrorReport) -> bool {
        let Ok(body) = serde_json::to_value(report) else {
            return false;
        };
        self.post_report(ERROR_PATH, body, "error").is_ok()
    }

    /// 正常关窗上报。
    pub fn post_close(&self, reason: &str) -> bool {
        let report = protocol::CloseReport {
            reason: reason.to_string(),
        };
        let Ok(body) = serde_json::to_value(&report) else {
            return false;
        };
        self.post_report(CLOSE_PATH, body, "close").is_ok()
    }

    fn post_report(
        &self,
        path: &str,
        body: serde_json::Value,
        what: &str,
    ) -> Result<(), HostError> {
        let response = http::post_json(&self.inner.endpoint, path, &body, REPORT_TIMEOUT)
            .map_err(map_http_host)?;
        match response.status {
            200 => {
                tracing::info!(target: "desk_pet", report = what, "已上报宿主");
                Ok(())
            }
            401 | 403 => Err(HostError::Unreachable(format!(
                "宿主拒绝了 {what} 上报（HTTP {}：实例已停用）",
                response.status
            ))),
            other => Err(HostError::Declined {
                code: format!("http_{other}"),
                message: error_message(&response.body),
            }),
        }
    }

    /// 能力调用（POST call）：恒 200 + `CallResponse`，方法级失败放 `ok:false`。
    pub(super) fn call(
        &self,
        method: &str,
        params: serde_json::Value,
        timeout: Duration,
    ) -> Result<serde_json::Value, CallError> {
        let id = self.inner.next_call.fetch_add(1, Ordering::Relaxed) + 1;
        let request = protocol::CallRequest {
            id,
            method: method.to_string(),
            params,
        };
        let body = serde_json::to_value(&request)
            .map_err(|e| CallError::Protocol(format!("CallRequest 序列化失败：{e}")))?;
        let response = http::post_json(&self.inner.endpoint, CALL_PATH, &body, timeout)
            .map_err(map_http_call)?;
        match response.status {
            200 => {
                let parsed: protocol::CallResponse = serde_json::from_slice(&response.body)
                    .map_err(|e| CallError::Protocol(format!("CallResponse 解析失败：{e}")))?;
                if parsed.id != id {
                    return Err(CallError::Protocol(format!(
                        "响应 id 不匹配（请求 {id}，响应 {}）",
                        parsed.id
                    )));
                }
                if parsed.ok {
                    Ok(parsed.result)
                } else {
                    let error = parsed.error.unwrap_or_else(|| {
                        protocol::ProtocolError::new(
                            protocol::error_code::CAPABILITY_UNAVAILABLE,
                            "宿主返回 ok:false 但没有 error 体",
                        )
                    });
                    Err(CallError::Declined {
                        code: error.code,
                        message: error.message,
                    })
                }
            }
            401 | 403 => {
                let message = format!("宿主令牌失效（HTTP {}）", response.status);
                // 401/403 = 宿主收回了这个实例：立即标记不可恢复，主循环关窗退出 4。
                self.inner
                    .state
                    .set_fatal(protocol::error_code::HOST_UNREACHABLE, message.clone());
                Err(CallError::Unreachable(message))
            }
            other => Err(CallError::Declined {
                code: format!("http_{other}"),
                message: error_message(&response.body),
            }),
        }
    }

    /// 拉起事件流线程（只生效一次；失败标记宿主不可达）。
    pub fn start_stream(&self) {
        if self.inner.stream_started.swap(true, Ordering::SeqCst) {
            tracing::warn!(target: "desk_pet", "事件流线程已启动，忽略重复调用");
            return;
        }
        match stream::spawn(Arc::clone(&self.inner)) {
            Ok(handle) => {
                *self
                    .inner
                    .stream_thread
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = Some(handle);
            }
            Err(error) => {
                self.inner.stream_started.store(false, Ordering::SeqCst);
                self.inner.state.set_fatal(
                    protocol::error_code::HOST_UNREACHABLE,
                    format!("事件流线程起不来：{error}"),
                );
            }
        }
    }

    /// 停止事件流并**有界**等线程收尾（关窗 / 停用 / 出错退出都要走）。
    pub fn stop_stream(&self) {
        self.inner.state.stop();
        let handle = self
            .inner
            .stream_thread
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let Some(handle) = handle else {
            return;
        };
        // std 没有 timed join：用一个只负责「join + 回信」的短命线程做有界等待。
        // WS 线程在 socket shutdown 后应立刻退出；2s 只是防真卡死拖住进程退出。
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("desk-pet-ws-join".to_string())
            .spawn(move || {
                let _ = handle.join();
                let _ = done_tx.send(());
            })
            .ok();
        match done_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(()) => tracing::info!(target: "desk_pet", "事件流线程已收尾"),
            Err(_) => tracing::warn!(
                target: "desk_pet",
                "事件流线程 2s 内未退出（不阻塞进程退出）"
            ),
        }
    }
}

/// HTTP 传输错误 → 握手/上报错误分类（连接拒绝 / 超时 = 宿主不可达）。
fn map_http_host(error: http::HttpError) -> HostError {
    match error {
        http::HttpError::Connect(_) | http::HttpError::Timeout | http::HttpError::Transport(_) => {
            HostError::Unreachable(error.message())
        }
        http::HttpError::Malformed(_) => HostError::Protocol(error.message()),
    }
}

/// HTTP 传输错误 → 能力调用错误分类。
fn map_http_call(error: http::HttpError) -> CallError {
    match error {
        http::HttpError::Timeout => CallError::Timeout,
        http::HttpError::Connect(_) | http::HttpError::Transport(_) => {
            CallError::Unreachable(error.message())
        }
        http::HttpError::Malformed(_) => CallError::Protocol(error.message()),
    }
}

/// 从宿主错误体里取人话：兼容 `{"error":{"code","message"}}` 与
/// `{"code","message"}` 两种形状；都不是就退回截断后的原文。
fn error_message(body: &[u8]) -> String {
    if let Ok(value) = serde_json::from_slice::<serde_json::Value>(body) {
        let message = value
            .get("error")
            .and_then(|error| error.get("message"))
            .or_else(|| value.get("message"))
            .and_then(serde_json::Value::as_str);
        if let Some(message) = message {
            return message.to_string();
        }
    }
    let text = String::from_utf8_lossy(body);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        "宿主返回了空错误体".to_string()
    } else {
        trimmed.chars().take(200).collect()
    }
}
