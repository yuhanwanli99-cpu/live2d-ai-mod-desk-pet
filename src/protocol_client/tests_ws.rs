//! 协议 2 事件流（WS）的单测：进程内 fake host + tungstenite 服务端（S6）。
//!
//! 与 `tests.rs` 分开：WS 用例要真起 socket、等重连退避，和纯 HTTP 用例的
//! 节奏不同；拆开也让两个文件都留在 500 行门禁内。

use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::{FrontendEventHub, FrontendEventItem, FrontendEventKind};

use super::ProtocolClient;

/// 构造一份合法的启动上下文（指向本机 fake host 的端口）。
fn context_for(port: u16) -> protocol::LaunchContext {
    protocol::LaunchContext {
        host_url: format!("http://127.0.0.1:{port}"),
        token: "token-123".to_string(),
        mod_id: "desk-pet".to_string(),
        mod_version: "1.0.0".to_string(),
        protocol: "2".to_string(),
        instance: 7,
    }
}

/// 建客户端 + 可订阅的 hub（订阅必须在 start_stream 之前建立）。
fn client_for(port: u16) -> (ProtocolClient, Arc<FrontendEventHub>) {
    let hub = Arc::new(FrontendEventHub::new());
    let client = ProtocolClient::new(&context_for(port), Arc::clone(&hub))
        .expect("loopback 上下文应可构造客户端");
    (client, hub)
}

// ─────────────────────── WS：快照 / 事件 / 去重 / 重连 / 停用 ───────────────────────

fn spawn_ws(
    script: impl FnOnce(tungstenite::WebSocket<TcpStream>) + Send + 'static,
) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 fake WS");
    let port = listener.local_addr().expect("读端口").port();
    let handle = std::thread::spawn(move || {
        let (stream, _) = listener.accept().expect("接受 WS 连接");
        let ws = tungstenite::accept(stream).expect("fake host 握手");
        script(ws);
    });
    (port, handle)
}

fn send_frame(ws: &mut tungstenite::WebSocket<TcpStream>, value: serde_json::Value) {
    ws.send(tungstenite::Message::Text(value.to_string()))
        .expect("fake host 发帧");
}

fn snapshot_frame(last_seq: u64, epoch: u64, voice_active: bool) -> serde_json::Value {
    serde_json::json!({
        "type": "snapshot",
        "data": {
            "last_seq": last_seq,
            "epoch": epoch,
            "session": "session-a",
            "turn": 4,
            "voice_active": voice_active
        }
    })
}

fn event_frame(seq: u64, kind: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "event",
        "data": {"seq": seq, "epoch": 3, "session": "session-a", "turn": 4, "kind": kind, "text": text}
    })
}

/// 与 [`collect_events`] 配套：先订阅再起流，这里只做收集。
fn drain(
    receiver: &live2d_ai_mod_system::FrontendEventReceiver,
    expected: usize,
    timeout: Duration,
) -> Vec<FrontendEventKind> {
    let deadline = Instant::now() + timeout;
    let mut out = Vec::new();
    while Instant::now() < deadline && out.len() < expected {
        if let Some(FrontendEventItem::Event(event)) = receiver.try_recv() {
            out.push(event.kind);
        } else {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    out
}

#[test]
fn ws_snapshot_events_dedupe_and_voice_resync() {
    let (port, server) = spawn_ws(|mut ws| {
        send_frame(&mut ws, snapshot_frame(5, 2, true));
        send_frame(
            &mut ws,
            serde_json::json!({"type": "playback", "data": {"active": true, "mouth": 0.5}}),
        );
        send_frame(&mut ws, event_frame(3, "user_line", "旧事件"));
        send_frame(&mut ws, event_frame(6, "user_line", "你好"));
        send_frame(&mut ws, event_frame(6, "user_line", "重复"));
        send_frame(&mut ws, event_frame(7, "sentence", "回答"));
        std::thread::sleep(Duration::from_millis(600));
    });
    let (client, hub) = client_for(port);
    let receiver = hub.subscribe(64);
    client.start_stream();
    let kinds = drain(&receiver, 3, Duration::from_secs(3));
    assert_eq!(
        kinds,
        vec![
            // 快照 voice_active=true 与本地 false 不一致 → 合成 VoiceStarted
            FrontendEventKind::VoiceStarted,
            FrontendEventKind::UserLine {
                text: "你好".to_string()
            },
            FrontendEventKind::Sentence {
                text: "回答".to_string()
            },
        ],
        "seq<=last_seq 的事件必须丢弃"
    );
    // playback 帧进本地状态（口型读的就是它）
    let deadline = Instant::now() + Duration::from_secs(2);
    while !client.playback().playback_active && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let playback = client.playback();
    assert!(playback.playback_active, "playback 帧应更新 active");
    assert_eq!(playback.mouth_level, Some(0.5));
    let state = client.frontend_state();
    assert_eq!(state.last_seq, 7, "游标只前进到最新事件");
    assert_eq!(state.epoch, 3);
    assert!(state.voice_active, "快照的 voice_active 被采纳");
    client.stop_stream();
    server.join().expect("fake host 收尾");
}

/// tungstenite 的 `accept_hdr` 回调返回 `Result<Response, ErrorResponse>`，Err 变体
/// 136 字节；这里只做只读捕获、没有可简化路径（测试代码）。
#[allow(clippy::result_large_err)]
#[test]
fn ws_reconnect_resumes_with_after_and_delivers_new_events() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 fake WS");
    let port = listener.local_addr().expect("读端口").port();
    let paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&paths);
    let server = std::thread::spawn(move || {
        for (index, connection) in listener.incoming().enumerate() {
            let stream = connection.expect("接受连接");
            let captured = Arc::clone(&captured);
            let mut ws = tungstenite::accept_hdr(
                stream,
                move |request: &tungstenite::handshake::server::Request, response| {
                    assert!(
                        request
                            .headers()
                            .get("authorization")
                            .and_then(|value| value.to_str().ok())
                            .is_some_and(|value| value == "Bearer token-123"),
                        "WS 握手必须带 Bearer 令牌（DESIGN §2.6）"
                    );
                    captured
                        .lock()
                        .expect("paths 锁")
                        .push(request.uri().to_string());
                    Ok(response)
                },
            )
            .expect("fake host 握手");
            if index == 0 {
                send_frame(&mut ws, snapshot_frame(1, 3, false));
                send_frame(&mut ws, event_frame(2, "sentence", "第一段"));
                drop(ws);
            } else {
                // 重连时宿主「先快照，再补 seq>after 的环内事件」：快照的
                // last_seq 是 4，补发 3 / 4——游标不能被快照跳过去，否则这两条丢。
                send_frame(&mut ws, snapshot_frame(4, 3, false));
                send_frame(&mut ws, event_frame(3, "sentence", "第二段"));
                send_frame(&mut ws, event_frame(4, "sentence", "第三段"));
                std::thread::sleep(Duration::from_millis(400));
                break;
            }
        }
    });
    let (client, hub) = client_for(port);
    let receiver = hub.subscribe(64);
    client.start_stream();
    let kinds = drain(&receiver, 3, Duration::from_secs(4));
    assert_eq!(
        kinds,
        vec![
            FrontendEventKind::Sentence {
                text: "第一段".to_string()
            },
            FrontendEventKind::Sentence {
                text: "第二段".to_string()
            },
            FrontendEventKind::Sentence {
                text: "第三段".to_string()
            },
        ],
        "重连快照之后的补发事件必须被采纳（游标不能跳到快照 last_seq）"
    );
    let paths = paths.lock().expect("paths 锁");
    assert_eq!(paths.len(), 2, "应发生一次重连：{paths:?}");
    assert!(
        paths[0].contains("after=0"),
        "首次连接只要快照：{}",
        paths[0]
    );
    assert!(
        paths[1].contains("after=2") && paths[1].contains("epoch=3"),
        "重连要带 after=last_seq 与 epoch：{}",
        paths[1]
    );
    assert_eq!(client.frontend_state().last_seq, 4);
    client.stop_stream();
    server.join().expect("fake host 收尾");
}

#[test]
fn ws_resync_adopts_snapshot_and_drops_older_than_the_snapshot_cursor() {
    let (port, server) = spawn_ws(|mut ws| {
        send_frame(&mut ws, snapshot_frame(2, 1, false));
        send_frame(&mut ws, event_frame(3, "sentence", "断线前"));
        // 事件环已不覆盖：宿主改发 resync 快照（权威 last_seq=5）。
        send_frame(
            &mut ws,
            serde_json::json!({
                "type": "resync",
                "data": {
                    "last_seq": 5,
                    "epoch": 2,
                    "session": "session-b",
                    "turn": 7,
                    "voice_active": false
                }
            }),
        );
        // resync 之后的旧 seq（4 <= 5）必须丢弃；新 seq（6）照常投递。
        send_frame(&mut ws, event_frame(4, "sentence", "旧事件"));
        send_frame(
            &mut ws,
            serde_json::json!({
                "type": "event",
                "data": {
                    "seq": 6,
                    "epoch": 2,
                    "session": "session-b",
                    "turn": 7,
                    "kind": "sentence",
                    "text": "新事件"
                }
            }),
        );
        std::thread::sleep(Duration::from_millis(400));
    });
    let (client, hub) = client_for(port);
    let receiver = hub.subscribe(64);
    client.start_stream();
    let kinds = drain(&receiver, 2, Duration::from_secs(3));
    assert_eq!(
        kinds,
        vec![
            FrontendEventKind::Sentence {
                text: "断线前".to_string()
            },
            FrontendEventKind::Sentence {
                text: "新事件".to_string()
            },
        ],
        "resync 快照之后的旧 seq 必须丢弃"
    );
    let state = client.frontend_state();
    assert_eq!(state.last_seq, 6);
    assert_eq!(state.epoch, 2, "resync 的 epoch 被采纳");
    assert_eq!(state.turn, Some(7));
    client.stop_stream();
    server.join().expect("fake host 收尾");
}

#[test]
fn ws_shutdown_frame_is_surfaced_and_stops_reconnect() {
    let (port, server) = spawn_ws(|mut ws| {
        send_frame(&mut ws, snapshot_frame(1, 1, false));
        send_frame(
            &mut ws,
            serde_json::json!({"type": "shutdown", "data": {"reason": "unload"}}),
        );
        std::thread::sleep(Duration::from_millis(300));
    });
    let (client, _hub) = client_for(port);
    client.start_stream();
    let deadline = Instant::now() + Duration::from_secs(2);
    while client.shutdown_reason().is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(client.shutdown_reason().as_deref(), Some("unload"));
    client.stop_stream();
    server.join().expect("fake host 收尾");
}

#[test]
fn stop_stream_leaves_no_thread_blocked_on_read() {
    // 宿主一直不发帧：客户端会阻塞在 read 上，stop_stream 必须能把它打断。
    let (port, server) = spawn_ws(|mut ws| {
        std::thread::sleep(Duration::from_millis(800));
        let _ = ws.send(tungstenite::Message::Ping(Vec::new()));
    });
    let (client, _hub) = client_for(port);
    client.start_stream();
    std::thread::sleep(Duration::from_millis(200));
    let started = Instant::now();
    client.stop_stream();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stop_stream 必须有界返回"
    );
    server.join().expect("fake host 收尾");
}
