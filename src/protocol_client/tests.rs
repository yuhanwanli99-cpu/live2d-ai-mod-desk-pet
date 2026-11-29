//! 协议 2 客户端的单测：用**进程内 fake host**（TcpListener + tungstenite）
//! 钉住握手 / 调用 / 事件续接 / 去重 / 重连 / 停用 / 失败分类。
//!
//! 为什么不依赖真宿主：桌宠仓要能脱离平台仓单独跑 `cargo test`（见 README
//! 门禁）；fake host 只实现 DESIGN §2 的线协议，不碰宿主实现。
//!
//! 网络测试全部用 `127.0.0.1:0`（系统分配端口），不占固定端口、不写盘。

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::FrontendEventHub;

use super::{CallError, HostError, ProtocolClient};

// ─────────────────────────── 小工具 ───────────────────────────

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

/// 建客户端 + 可订阅的 hub（WS 事件测试用）。
fn client_for(port: u16) -> (ProtocolClient, Arc<FrontendEventHub>) {
    let hub = Arc::new(FrontendEventHub::new());
    let client = ProtocolClient::new(&context_for(port), Arc::clone(&hub))
        .expect("loopback 上下文应可构造客户端");
    (client, hub)
}

struct CapturedRequest {
    head: String,
    body: Vec<u8>,
}

/// 读一个 HTTP 请求（头 + Content-Length 体）。
fn read_request(stream: &mut TcpStream) -> CapturedRequest {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        let read = stream.read(&mut chunk).expect("读请求头");
        if read == 0 {
            panic!("请求头没读完连接就断了");
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let content_length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while buffer.len() < header_end + content_length {
        let read = stream.read(&mut chunk).expect("读请求体");
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
    let body = buffer[header_end..(header_end + content_length).min(buffer.len())].to_vec();
    CapturedRequest { head, body }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn response(status: u16, body: &[u8], extra_headers: &str) -> Vec<u8> {
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\n{extra_headers}Connection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    out.extend_from_slice(body);
    out
}

fn json_response(status: u16, body: &serde_json::Value) -> Vec<u8> {
    response(status, body.to_string().as_bytes(), "")
}

/// chunked 响应（覆盖 `Transfer-Encoding: chunked` 分支）。
fn chunked_response(status: u16, body: &serde_json::Value) -> Vec<u8> {
    let text = body.to_string();
    let (first, second) = text.split_at(text.len() / 2);
    let mut out = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    for part in [first, second] {
        out.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
        out.extend_from_slice(part.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

/// 起一个只应答一次的 HTTP fake host，返回端口与线程句柄。
fn spawn_http(
    responder: impl FnOnce(CapturedRequest) -> Vec<u8> + Send + 'static,
) -> (u16, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("绑定 fake host");
    let port = listener.local_addr().expect("读端口").port();
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("接受连接");
        let request = read_request(&mut stream);
        let bytes = responder(request);
        let _ = stream.write_all(&bytes);
        let _ = stream.flush();
    });
    (port, handle)
}

fn welcome_json() -> serde_json::Value {
    serde_json::json!({
        "protocol": "2",
        "host_version": "0.8.0-rc.3",
        "mod_id": "desk-pet",
        "session_id": "session-a",
        "capabilities": protocol::capability::ALL,
        "event_seq": 12,
        "epoch": 3,
        "config": {"opacity": 0.5, "skin": "bai/runtime/bai.model3.json"},
        "model": {
            "root": "/tmp/live2d-models",
            "builtin_rel_path": "bai/runtime/bai.model3.json",
            "entries": [{"name": "bai", "rel_path": "bai/runtime/bai.model3.json"}]
        },
        "playback": {"active": false, "mouth": null},
        "frontend": {
            "last_seq": 12,
            "epoch": 3,
            "session": "session-a",
            "turn": 4,
            "voice_active": false
        }
    })
}

// ─────────────────────────── HTTP：握手 / 调用 ───────────────────────────

#[test]
fn hello_sends_capability_protocol_and_parses_welcome() {
    let (port, server) = spawn_http(|request| {
        assert!(
            request.head.starts_with("POST /api/v1/mod-runtime/hello "),
            "握手路径必须逐字命中 DESIGN §2.1：{}",
            request.head
        );
        assert!(
            request.head.contains("Authorization: Bearer token-123"),
            "必须带 Bearer 令牌"
        );
        let hello: protocol::Hello = serde_json::from_slice(&request.body).expect("Hello 形状");
        assert_eq!(hello.protocol, "2");
        assert_eq!(hello.mod_id, "desk-pet");
        assert_eq!(
            hello.capabilities,
            protocol::capability::ALL
                .iter()
                .map(|capability| (*capability).to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(hello.last_event_seq, 0, "新进程只要快照");
        json_response(200, &welcome_json())
    });
    let (client, _hub) = client_for(port);
    let welcome = client.hello().expect("hello 应成功");
    assert_eq!(welcome.protocol, "2");
    assert_eq!(welcome.mod_id, "desk-pet");
    assert_eq!(welcome.event_seq, 12);
    assert_eq!(welcome.session_id, "session-a");
    assert!(protocol::missing_required(&welcome.capabilities).is_empty());
    server.join().expect("fake host 收尾");
}

#[test]
fn hello_401_is_host_unreachable() {
    let (port, server) = spawn_http(|_| {
        json_response(
            401,
            &serde_json::json!({"ok": false, "error": {"code": "unauthorized", "message": "bad"}}),
        )
    });
    let (client, _hub) = client_for(port);
    let error = client.hello().expect_err("401 必须失败");
    assert!(
        matches!(error, HostError::Unreachable(_)),
        "401 归宿主不可达（DESIGN §4）：{error:?}"
    );
    server.join().expect("fake host 收尾");
}

#[test]
fn hello_409_protocol_incompatible_is_protocol_error() {
    let (port, server) = spawn_http(|_| {
        json_response(
            409,
            &serde_json::json!({"code": "protocol_incompatible", "message": "协议不兼容"}),
        )
    });
    let (client, _hub) = client_for(port);
    match client.hello().expect_err("409 必须失败") {
        HostError::Protocol(message) => assert!(message.contains("协议不兼容"), "{message}"),
        other => panic!("409 应归协议错误：{other:?}"),
    }
    server.join().expect("fake host 收尾");
}

#[test]
fn call_parses_ok_result_from_a_chunked_response() {
    let (port, server) = spawn_http(|request| {
        let call: protocol::CallRequest =
            serde_json::from_slice(&request.body).expect("CallRequest");
        assert_eq!(call.method, protocol::method::SESSION_SAY);
        chunked_response(
            200,
            &serde_json::json!({"id": call.id, "ok": true, "result": {"accepted": true}}),
        )
    });
    let (client, _hub) = client_for(port);
    assert!(
        client.say("你好"),
        "chunked 响应的 result.accepted 应被采纳"
    );
    server.join().expect("fake host 收尾");
}

#[test]
fn call_ok_false_maps_to_declined_with_stable_code() {
    let (port, server) = spawn_http(|request| {
        let call: protocol::CallRequest =
            serde_json::from_slice(&request.body).expect("CallRequest");
        json_response(
            200,
            &serde_json::json!({
                "id": call.id,
                "ok": false,
                "error": {"code": "capability_unavailable", "message": "没注入 speech"}
            }),
        )
    });
    let (client, _hub) = client_for(port);
    let error = client
        .call(
            protocol::method::SPEECH_RECOGNIZE,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .expect_err("ok:false 必须失败");
    match error {
        CallError::Declined { code, .. } => {
            assert_eq!(code, protocol::error_code::CAPABILITY_UNAVAILABLE)
        }
        other => panic!("应归 Declined：{other:?}"),
    }
    server.join().expect("fake host 收尾");
}

#[test]
fn call_401_marks_host_unreachable() {
    let (port, server) = spawn_http(|_| {
        json_response(
            401,
            &serde_json::json!({"code": "unauthorized", "message": "token revoked"}),
        )
    });
    let (client, _hub) = client_for(port);
    let error = client
        .call(
            protocol::method::PLAYBACK_SNAPSHOT,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .expect_err("401 必须失败");
    assert!(matches!(error, CallError::Unreachable(_)), "{error:?}");
    let fatal = client.fatal().expect("401 应标记不可恢复");
    assert_eq!(fatal.code, protocol::error_code::HOST_UNREACHABLE);
    server.join().expect("fake host 收尾");
}

#[test]
fn call_timeout_is_classified_as_timeout() {
    let (port, server) = spawn_http(|_| {
        // 收下请求后故意不回，让客户端超时（150ms），再慢吞吞地关掉连接。
        std::thread::sleep(Duration::from_millis(400));
        Vec::new()
    });
    let (client, _hub) = client_for(port);
    let started = Instant::now();
    let error = client
        .call(
            protocol::method::EVENT_SNAPSHOT,
            serde_json::json!({}),
            Duration::from_millis(150),
        )
        .expect_err("应超时");
    assert!(matches!(error, CallError::Timeout), "{error:?}");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "超时不能拖过预算"
    );
    server.join().expect("fake host 收尾");
}

#[test]
fn speech_errors_map_back_to_stable_speech_error_codes() {
    let cases = [
        (
            "asr_unconfigured: no key",
            live2d_ai_mod_system::SpeechError::Unconfigured,
        ),
        (
            "asr_invalid_input: empty wav",
            live2d_ai_mod_system::SpeechError::InvalidInput,
        ),
        (
            "asr_too_large: > 8MiB",
            live2d_ai_mod_system::SpeechError::TooLarge,
        ),
        (
            "asr_too_long: > 120s",
            live2d_ai_mod_system::SpeechError::TooLong,
        ),
        (
            "asr_upstream_unreachable: timeout",
            live2d_ai_mod_system::SpeechError::Unreachable,
        ),
    ];
    for (message, expected) in cases {
        let (port, server) = spawn_http(move |request| {
            let call: protocol::CallRequest =
                serde_json::from_slice(&request.body).expect("CallRequest");
            json_response(
                200,
                &serde_json::json!({
                    "id": call.id,
                    "ok": false,
                    "error": {"code": "speech_failed", "message": message}
                }),
            )
        });
        let (client, _hub) = client_for(port);
        let request = live2d_ai_mod_system::SpeechRequest {
            audio: vec![1, 2, 3],
            audio_kind: live2d_ai_mod_system::SpeechAudio::Wav,
        };
        let error = client.speech_recognize(request).expect_err("应失败");
        assert_eq!(error, expected, "稳定码映射：{message}");
        server.join().expect("fake host 收尾");
    }
}

// ─────────────────────────── 启动上下文校验 ───────────────────────────

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
        .collect()
}

fn valid_env() -> HashMap<String, String> {
    let context = context_for(18080);
    env(&[
        (protocol::env::HOST_URL, context.host_url.as_str()),
        (protocol::env::TOKEN, context.token.as_str()),
        (protocol::env::MOD_ID, context.mod_id.as_str()),
        (protocol::env::MOD_VERSION, context.mod_version.as_str()),
        (protocol::env::PROTOCOL, context.protocol.as_str()),
        (protocol::env::INSTANCE, "29"),
    ])
}

fn validate(map: &HashMap<String, String>) -> Result<protocol::LaunchContext, super::LaunchError> {
    super::launch::validate_context(|key| map.get(key).cloned())
}

#[test]
fn context_missing_variable_fails_as_host_context_missing() {
    let mut map = valid_env();
    map.remove(protocol::env::TOKEN);
    let error = validate(&map).expect_err("缺令牌必须失败");
    assert_eq!(error.code, protocol::error_code::HOST_CONTEXT_MISSING);
    assert!(
        error.message.contains("LIVE2D_MOD_TOKEN"),
        "{}",
        error.message
    );
}

#[test]
fn protocol_1_or_unknown_is_rejected_with_the_stable_message() {
    for raw in ["1", "3"] {
        let mut map = valid_env();
        map.insert(protocol::env::PROTOCOL.to_string(), raw.to_string());
        let error = validate(&map).expect_err("非协议 2 必须拒绝");
        assert_eq!(error.code, protocol::error_code::PROTOCOL_INCOMPATIBLE);
        assert!(error.message.contains("协议不兼容"), "{}", error.message);
    }
}

#[test]
fn non_loopback_host_is_refused_before_the_token_leaves_the_process() {
    for host in [
        "http://192.168.1.5:18080",
        "https://127.0.0.1:18080",
        "http://x/y:1",
    ] {
        let mut map = valid_env();
        map.insert(protocol::env::HOST_URL.to_string(), host.to_string());
        let error = validate(&map).expect_err("地址不合法必须拒绝");
        assert_eq!(error.code, protocol::error_code::HOST_CONTEXT_MISSING);
    }
}

#[test]
fn bad_instance_is_reported_as_missing_context() {
    let mut map = valid_env();
    map.insert(
        protocol::env::INSTANCE.to_string(),
        "not-a-number".to_string(),
    );
    let error = validate(&map).expect_err("坏实例号必须拒绝");
    assert_eq!(error.code, protocol::error_code::HOST_CONTEXT_MISSING);
}

#[test]
fn a_valid_environment_round_trips_into_launch_context() {
    let map = valid_env();
    let context = validate(&map).expect("合法环境应通过");
    assert_eq!(context.protocol, "2");
    assert_eq!(context.instance, 29);
    assert_eq!(context.mod_id, "desk-pet");
    assert_eq!(
        context.host_and_port().expect("地址可解析"),
        ("127.0.0.1".to_string(), 18080)
    );
}

#[test]
fn localhost_is_accepted_as_loopback() {
    let mut map = valid_env();
    map.insert(
        protocol::env::HOST_URL.to_string(),
        "http://localhost:18080".to_string(),
    );
    let context = validate(&map).expect("localhost 是本机回环");
    assert_eq!(context.host_and_port().expect("可解析").0, "localhost");
}
