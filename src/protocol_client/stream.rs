//! 协议 2 事件流（WS）的线程、重连与帧分发（S6，DESIGN §2.6 / §4）。
//!
//! # 一条单向通道
//!
//! 宿主 -> Mod 是单向 WS：连接后先发 snapshot，随后是 event / playback /
//! heartbeat / resync / shutdown。客户端命令一律走 HTTP，所以这里没有写路径
//!（ping 的自动 pong 由 tungstenite 处理）。
//!
//! # 续接与去重
//!
//! - 新进程首次连接带 `after=0&epoch=0`：只要权威快照 + 之后增量；
//! - 重连带 `after=last_seq&epoch=epoch`：宿主先发快照，再补环内 `seq>last_seq`；
//! - snapshot / resync 交给 [`super::state::SharedState::adopt_snapshot`] 无条件采纳；
//! - 每条 event 先比 `last_seq`，`seq <= last_seq` 丢弃——断线恢复不重复执行旧事件。
//!
//! # 可停止
//!
//! WS 读是阻塞的。停止时不能只置标志再 `join`（读还堵在 socket 上），这里在
//! 连接成功时把 TcpStream 的 `try_clone` 存进共享槽；[`super::ProtocolClient::stop_stream`]
//! 调 `shutdown(Both)` 让读立刻返回，线程随即退出——关窗 / 停用路径不泄漏线程。
//!
//! # 断线重连与「宿主不可达」
//!
//! 退避 200ms 起、翻倍到 2s 封顶；**连续 30 秒**都建不起连接才判宿主不可达
//!（DESIGN §4）。单次失败只记日志，不惊动窗。

use std::io::ErrorKind;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use live2d_ai_mod_protocol as protocol;
use tungstenite::Message;

use super::Inner;

/// 重连退避起点（DESIGN §4：200ms 起）。
const BACKOFF_START: Duration = Duration::from_millis(200);
/// 重连退避上限（DESIGN §4：2s 封顶）。
const BACKOFF_MAX: Duration = Duration::from_secs(2);
/// 连续建不起连接这么久 ⇒ 宿主不可达（DESIGN §4：连续 30s）。
const OUTAGE_LIMIT: Duration = Duration::from_secs(30);
/// WS 握手阶段的读写超时（握手卡住不能无限占着线程）。
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// 重连等待按小片睡，stop 才能及时打断。
const SLEEP_SLICE: Duration = Duration::from_millis(50);

/// 起 WS 线程（只允许起一次；重复调用由上层保证）。
pub(super) fn spawn(inner: Arc<Inner>) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("desk-pet-ws".to_string())
        .spawn(move || run(&inner))
}

/// 线程主体：连接 → 泵帧 → 断开 → 退避重连，直到 stop / shutdown / 宿主不可达。
fn run(inner: &Arc<Inner>) {
    let mut backoff = BACKOFF_START;
    let mut outage_since: Option<Instant> = None;
    while !inner.state.is_stopped() {
        // 必须在 connect 之前取：connect 成功会把 saw_stream 置真，
        // 之后再读就永远「像在续接」了（首连也会被当成重连）。
        let resuming = inner.state.resume_cursor().is_some();
        match connect(inner) {
            Ok(mut ws) => {
                outage_since = None;
                backoff = BACKOFF_START;
                // 续接连接的快照不推进去重游标（宿主会补发事件，见 state.rs）。
                let outcome = pump(inner, &mut ws, resuming);
                inner.state.clear_socket();
                if inner.state.is_stopped() {
                    break;
                }
                match outcome {
                    // shutdown 帧：宿主停用本 Mod，主循环会关窗退出，不再重连。
                    Ok(()) => break,
                    Err(reason) => {
                        tracing::warn!(target: "desk_pet", %reason, "事件流中断，准备重连");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(target: "desk_pet", %error, "事件流连接失败，准备重试");
            }
        }

        // 从「这一轮没有可用连接」开始计时；连续 30s 都连不上才判宿主不可达。
        let since = *outage_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= OUTAGE_LIMIT {
            inner.state.set_fatal(
                protocol::error_code::HOST_UNREACHABLE,
                format!(
                    "宿主事件流连续 {}s 不可达（最后一次连接失败后未恢复）",
                    OUTAGE_LIMIT.as_secs()
                ),
            );
            break;
        }
        if !sleep_unless_stopped(inner, backoff) {
            break;
        }
        backoff = (backoff * 2).min(BACKOFF_MAX);
        tracing::debug!(
            target: "desk_pet",
            backoff_ms = backoff.as_millis(),
            "事件流重连退避"
        );
    }
    inner.state.clear_socket();
    tracing::info!(target: "desk_pet", "事件流线程退出");
}

/// 建一条 WS 连接（含鉴权头与续接参数）；失败返回人话。
fn connect(inner: &Inner) -> Result<tungstenite::WebSocket<TcpStream>, String> {
    let cursor = inner.state.resume_cursor();
    let (after, epoch) = cursor.unwrap_or((0, 0));
    // lead 复验要的证据行：首次连接 / 重连分开记（形如 ws_reconnect after=<n>）。
    match cursor {
        Some(_) => tracing::info!(target: "desk_pet", "ws_reconnect after={after} epoch={epoch}"),
        None => tracing::info!(target: "desk_pet", "ws_connected after=0 epoch=0"),
    }
    let path = format!("{}?after={after}&epoch={epoch}", super::EVENTS_PATH);
    let uri_text = format!("ws://{}:{}{path}", inner.endpoint.host, inner.endpoint.port);
    let uri: tungstenite::http::Uri = uri_text
        .parse()
        .map_err(|e| format!("事件流地址不合法（{uri_text}）：{e}"))?;
    let addr = (inner.endpoint.host.as_str(), inner.endpoint.port)
        .to_socket_addrs()
        .map_err(|e| format!("解析宿主地址失败：{e}"))?
        .next()
        .ok_or_else(|| "宿主地址没有可用 IP".to_string())?;
    let stream = TcpStream::connect_timeout(&addr, super::CONNECT_TIMEOUT)
        .map_err(|e| format!("建连失败（{addr}）：{e}"))?;
    let _ = stream.set_nodelay(true);
    stream
        .set_read_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(|e| format!("设置握手超时失败：{e}"))?;
    stream
        .set_write_timeout(Some(HANDSHAKE_TIMEOUT))
        .map_err(|e| format!("设置握手超时失败：{e}"))?;
    // 留一个可 shutdown 的克隆：停止时用它把阻塞读打断。
    let watchdog = stream
        .try_clone()
        .map_err(|e| format!("克隆事件流 socket 失败：{e}"))?;
    let request = tungstenite::ClientRequestBuilder::new(uri)
        .with_header("Authorization", format!("Bearer {}", inner.endpoint.token));
    let (ws, _response) =
        tungstenite::client(request, stream).map_err(|e| format!("WS 握手失败：{e}"))?;
    ws.get_ref()
        .set_read_timeout(None)
        .map_err(|e| format!("清除读超时失败：{e}"))?;
    ws.get_ref()
        .set_write_timeout(None)
        .map_err(|e| format!("清除写超时失败：{e}"))?;
    inner.state.install_socket(watchdog);
    inner.state.note_stream_connected();
    Ok(ws)
}

/// 泵帧直到 shutdown（Ok）或断开（Err）。
fn pump(
    inner: &Inner,
    ws: &mut tungstenite::WebSocket<TcpStream>,
    resuming: bool,
) -> Result<(), String> {
    loop {
        let message = match ws.read() {
            Ok(message) => message,
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return Err("宿主关闭了事件流".to_string());
            }
            Err(tungstenite::Error::Io(error))
                if matches!(
                    error.kind(),
                    ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
                ) =>
            {
                return Err(format!("事件流 socket 断开：{error}"));
            }
            Err(error) => return Err(format!("读事件流失败：{error}")),
        };
        match message {
            Message::Text(text) => {
                if handle_frame(inner, &text, resuming) {
                    return Ok(());
                }
            }
            // 协议只有文本帧；二进制帧前向兼容地忽略。
            Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            Message::Close(_) => return Err("宿主发来 WS close".to_string()),
        }
    }
}

/// 处理一帧；返回 true 表示收到 shutdown（不再重连）。
fn handle_frame(inner: &Inner, text: &str, resuming: bool) -> bool {
    let frame: protocol::StreamFrame = match serde_json::from_str(text) {
        Ok(frame) => frame,
        Err(error) => {
            tracing::warn!(target: "desk_pet", %error, "事件流帧不是合法 JSON，已忽略");
            return false;
        }
    };
    match frame.frame_type.as_str() {
        protocol::frame_type::SNAPSHOT | protocol::frame_type::RESYNC => {
            // 新进程首连的快照推进游标；重连快照**不**推进（等补发事件推进）；
            // 显式 resync 无条件推进（环已不覆盖，没有补发）。
            let advance = !resuming || frame.frame_type == protocol::frame_type::RESYNC;
            match serde_json::from_value::<protocol::FrontendSnapshotInfo>(frame.data) {
                Ok(snapshot) => inner.state.adopt_snapshot(&inner.hub, snapshot, advance),
                Err(error) => tracing::warn!(
                    target: "desk_pet",
                    %error,
                    frame_type = frame.frame_type,
                    "快照帧解析失败，已忽略"
                ),
            }
        }
        protocol::frame_type::EVENT => {
            match serde_json::from_value::<protocol::FrontendEventInfo>(frame.data) {
                Ok(event) => inner.state.apply_event(&inner.hub, event),
                Err(error) => tracing::warn!(
                    target: "desk_pet",
                    %error,
                    "事件帧解析失败，已忽略"
                ),
            }
        }
        protocol::frame_type::PLAYBACK => {
            match serde_json::from_value::<protocol::PlaybackSnapshot>(frame.data) {
                Ok(snapshot) => inner
                    .state
                    .set_playback(live2d_ai_mod_system::PlaybackReading {
                        playback_active: snapshot.active,
                        mouth_level: snapshot.mouth,
                    }),
                Err(error) => tracing::warn!(
                    target: "desk_pet",
                    %error,
                    "playback 帧解析失败，已忽略"
                ),
            }
        }
        protocol::frame_type::HEARTBEAT => {}
        protocol::frame_type::SHUTDOWN => {
            let reason = frame
                .data
                .get("reason")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("shutdown");
            inner.state.set_shutdown(reason);
            return true;
        }
        other => {
            tracing::debug!(target: "desk_pet", frame_type = other, "忽略未知事件流帧");
        }
    }
    false
}

/// 分片睡眠，期间响应 stop；返回 false 表示被 stop。
fn sleep_unless_stopped(inner: &Inner, total: Duration) -> bool {
    let deadline = Instant::now() + total;
    loop {
        if inner.state.is_stopped() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep(SLEEP_SLICE.min(deadline - now));
    }
}
