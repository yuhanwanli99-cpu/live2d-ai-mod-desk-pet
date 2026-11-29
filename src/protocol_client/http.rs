//! 最小 HTTP/1.1 客户端（S6 协议 2 的本机回环请求）。
//!
//! # 为什么手写而不是引入 hyper / reqwest
//!
//! - 本仓依赖图已经因为 wgpu 很重；协议只走 http://127.0.0.1:<port>（DESIGN §2：
//!   loopback 之外不监听），TLS / 连接池 / HTTP/2 一样都用不上；
//! - 需求只有「POST 一段 JSON、读一段 JSON」，真用到的 RFC 7230 部分不到两百行；
//! - 独立发行物的供应链面越小越好审计——桌宠进程里不需要第二个 HTTP 栈。
//!
//! 支持范围刻意最小：POST + JSON、Authorization: Bearer、Content-Length 与
//! Transfer-Encoding: chunked 两种响应体、Connection: close、整体超时。
//! **不支持**：重定向、cookie、压缩、HTTPS、连接复用——宿主端点没有这些语义。
//!
//! # 失败分类为什么分这么细
//!
//! DESIGN §4 要求「宿主不可达 → 退出码 4」。于是这里必须把「连不上 / 超时」
//!（[`HttpError::Connect`] / [`HttpError::Timeout`]）与「连上了但响应不对」
//!（[`HttpError::Malformed`] / [`HttpError::Transport`]）分开，让上层能如实分类；
//! 全归成一个 String 就只能在错误文案里猜。

use std::fmt::Write as _;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

/// 连接建立上限：loopback 正常是毫秒级，连不上要尽快失败（调用方还有总超时）。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
/// 单次响应体上限。握手 / 模型目录 / 识别文本都远小于它；超出按协议错误处理。
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
/// 响应头上限。正常宿主一屏都放不满。
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// 单次 read 的缓冲大小。
const READ_CHUNK: usize = 8 * 1024;

/// 一个已授权的宿主端点（host:port + Bearer 令牌）。
///
/// 令牌只活在这个结构里：不进日志、不进错误文案（不派生 Debug，
/// Clone 给能力闭包按需克隆）。
#[derive(Clone)]
pub(super) struct Endpoint {
    pub host: String,
    pub port: u16,
    pub token: String,
}

/// 一次 HTTP 交互的结果：状态码 + 原始响应体（调用方自己解 JSON）。
pub(super) struct HttpResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

/// 传输层失败分类（见模块头注）。
#[derive(Debug)]
pub(super) enum HttpError {
    /// 解析地址 / 建连失败：宿主进程不在、端口没监听、地址非法。
    Connect(String),
    /// 连接 / 读写超时。
    Timeout,
    /// 连上了，但收发中途断开或响应不完整。
    Transport(String),
    /// 响应不是合法 HTTP（状态行 / 头 / 长度不对）。
    Malformed(String),
}

impl HttpError {
    /// 给人看的稳定描述（不含令牌）。
    pub fn message(&self) -> String {
        match self {
            Self::Connect(detail) => format!("连不上宿主：{detail}"),
            Self::Timeout => "宿主请求超时".to_string(),
            Self::Transport(detail) => format!("与宿主传输中断：{detail}"),
            Self::Malformed(detail) => format!("宿主响应不合法：{detail}"),
        }
    }
}

/// POST 一段 JSON 到 `path` 并读完整响应体。
///
/// `timeout` 是**整体**上限（连接 + 写 + 读）；调用方按方法给不同预算
///（speech 长、config 短）。Connection: close 让宿主回完即断，这里不必
/// 处理 keep-alive。
pub(super) fn post_json(
    endpoint: &Endpoint,
    path: &str,
    body: &serde_json::Value,
    timeout: Duration,
) -> Result<HttpResponse, HttpError> {
    let addr = resolve(endpoint)?;
    let deadline = Instant::now() + timeout;
    let mut stream = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT.min(timeout))
        .map_err(classify_connect)?;
    let _ = stream.set_nodelay(true);
    stream
        .set_write_timeout(Some(timeout))
        .map_err(classify_io)?;

    let payload = serde_json::to_vec(body)
        .map_err(|e| HttpError::Malformed(format!("请求体序列化失败：{e}")))?;
    let mut request = String::with_capacity(256);
    // 写入 String 不会失败；let _ 避免为一个不可能的分支加 unwrap。
    let _ = write!(
        request,
        "POST {path} HTTP/1.1\r\nHost: {}:{}\r\nAuthorization: Bearer {}\r\n\
         Content-Type: application/json\r\nAccept: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.host,
        endpoint.port,
        endpoint.token,
        payload.len()
    );
    stream.write_all(request.as_bytes()).map_err(classify_io)?;
    stream.write_all(&payload).map_err(classify_io)?;
    stream.flush().map_err(classify_io)?;

    let mut reader = Reader::new(&mut stream, deadline);
    read_response(&mut reader)
}

/// 解析 host:port（host 可能是 localhost，交给系统解析）。
fn resolve(endpoint: &Endpoint) -> Result<SocketAddr, HttpError> {
    let mut addrs = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|e| {
            HttpError::Connect(format!(
                "解析宿主地址 {}:{} 失败：{e}",
                endpoint.host, endpoint.port
            ))
        })?;
    addrs
        .next()
        .ok_or_else(|| HttpError::Connect(format!("宿主地址没有可用 IP：{}", endpoint.host)))
}

/// 建连错误分类：超时与「连不上」要分开（前者重试可能好，后者宿主不在）。
fn classify_connect(error: io::Error) -> HttpError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => HttpError::Timeout,
        _ => HttpError::Connect(error.to_string()),
    }
}

fn classify_io(error: io::Error) -> HttpError {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => HttpError::Timeout,
        _ => HttpError::Transport(error.to_string()),
    }
}

/// 读响应：状态行 + 头 + 体（按 chunked / content-length / 读到 EOF 三种）。
fn read_response(reader: &mut Reader<'_>) -> Result<HttpResponse, HttpError> {
    let header_bytes = reader.read_until_double_crlf()?;
    let header_text = std::str::from_utf8(&header_bytes)
        .map_err(|e| HttpError::Malformed(format!("响应头不是 UTF-8：{e}")))?;
    let mut lines = header_text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = parse_status(status_line)?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => content_length = value.trim().parse::<usize>().ok(),
            "transfer-encoding" => {
                chunked = value.trim().to_ascii_lowercase().contains("chunked");
            }
            _ => {}
        }
    }

    let body = if chunked {
        read_chunked(reader)?
    } else if let Some(length) = content_length {
        if length > MAX_BODY_BYTES {
            return Err(HttpError::Malformed(format!(
                "响应体声明 {length} 字节，超过上限 {MAX_BODY_BYTES}"
            )));
        }
        reader.read_exact_bytes(length)?
    } else {
        reader.read_to_eof()?
    };
    Ok(HttpResponse { status, body })
}

/// 解析 "HTTP/1.1 200 OK" 的状态码。
fn parse_status(line: &str) -> Result<u16, HttpError> {
    line.split_whitespace()
        .nth(1)
        .ok_or_else(|| HttpError::Malformed(format!("状态行缺少状态码：{line:?}")))?
        .parse::<u16>()
        .map_err(|e| HttpError::Malformed(format!("状态码不合法（{line:?}）：{e}")))
}

/// 解码 chunked 响应体（含 trailer 段）。
fn read_chunked(reader: &mut Reader<'_>) -> Result<Vec<u8>, HttpError> {
    let mut body = Vec::new();
    loop {
        let line = reader.read_line()?;
        let text = std::str::from_utf8(&line)
            .map_err(|e| HttpError::Malformed(format!("chunk 长度行不是 UTF-8：{e}")))?;
        let size_text = text
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|e| HttpError::Malformed(format!("chunk 长度不合法（{size_text:?}）：{e}")))?;
        if size == 0 {
            // trailer：读到空行为止（宿主一般不发明 trailer）。
            loop {
                let trailer = reader.read_line()?;
                if trailer == b"\r\n" {
                    break;
                }
            }
            return Ok(body);
        }
        if body.len().saturating_add(size) > MAX_BODY_BYTES {
            return Err(HttpError::Malformed(format!(
                "chunked 响应体超过上限 {MAX_BODY_BYTES}"
            )));
        }
        body.extend_from_slice(&reader.read_exact_bytes(size)?);
        let crlf = reader.read_exact_bytes(2)?;
        if crlf != b"\r\n" {
            return Err(HttpError::Malformed("chunk 数据后缺少 CRLF".to_string()));
        }
    }
}

/// 带缓冲与整体截止时间的读取器（避免每次 read 都从 socket 重来）。
struct Reader<'a> {
    stream: &'a mut TcpStream,
    pending: Vec<u8>,
    deadline: Instant,
}

impl<'a> Reader<'a> {
    fn new(stream: &'a mut TcpStream, deadline: Instant) -> Self {
        Self {
            stream,
            pending: Vec::new(),
            deadline,
        }
    }

    /// 从 socket 再读一段；返回 0 表示对端 EOF。
    ///
    /// 每次读前按剩余预算重设读超时：单个大响应也能被整体 deadline 卡住，
    /// 不会被「每次 read 重新计时」拖成无限等。
    fn read_some(&mut self) -> Result<usize, HttpError> {
        let now = Instant::now();
        if now >= self.deadline {
            return Err(HttpError::Timeout);
        }
        let remaining = self.deadline - now;
        self.stream
            .set_read_timeout(Some(remaining.max(Duration::from_millis(1))))
            .map_err(classify_io)?;
        let mut chunk = [0_u8; READ_CHUNK];
        match self.stream.read(&mut chunk) {
            Ok(n) => {
                self.pending.extend_from_slice(&chunk[..n]);
                Ok(n)
            }
            Err(error) => Err(classify_io(error)),
        }
    }

    fn take(&mut self, count: usize) -> Vec<u8> {
        let out = self.pending[..count].to_vec();
        self.pending.drain(..count);
        out
    }

    fn read_exact_bytes(&mut self, count: usize) -> Result<Vec<u8>, HttpError> {
        while self.pending.len() < count {
            if self.read_some()? == 0 {
                return Err(HttpError::Transport(format!(
                    "响应在读完之前断开（还需要 {} 字节）",
                    count - self.pending.len()
                )));
            }
            if self.pending.len() > MAX_BODY_BYTES {
                return Err(HttpError::Malformed(format!(
                    "响应体超过上限 {MAX_BODY_BYTES}"
                )));
            }
        }
        Ok(self.take(count))
    }

    fn read_line(&mut self) -> Result<Vec<u8>, HttpError> {
        loop {
            if let Some(position) = find_subslice(&self.pending, b"\r\n") {
                return Ok(self.take(position + 2));
            }
            if self.pending.len() > MAX_HEADER_BYTES {
                return Err(HttpError::Malformed(format!(
                    "单行响应超过上限 {MAX_HEADER_BYTES}"
                )));
            }
            if self.read_some()? == 0 {
                return Err(HttpError::Transport("响应按行读取时断开".to_string()));
            }
        }
    }

    fn read_until_double_crlf(&mut self) -> Result<Vec<u8>, HttpError> {
        loop {
            if let Some(position) = find_subslice(&self.pending, b"\r\n\r\n") {
                return Ok(self.take(position + 4));
            }
            if self.pending.len() > MAX_HEADER_BYTES {
                return Err(HttpError::Malformed(format!(
                    "响应头超过上限 {MAX_HEADER_BYTES}"
                )));
            }
            if self.read_some()? == 0 {
                return Err(HttpError::Transport("响应头没读完就断开".to_string()));
            }
        }
    }

    fn read_to_eof(&mut self) -> Result<Vec<u8>, HttpError> {
        loop {
            if self.pending.len() > MAX_BODY_BYTES {
                return Err(HttpError::Malformed(format!(
                    "响应体超过上限 {MAX_BODY_BYTES}"
                )));
            }
            if self.read_some()? == 0 {
                return Ok(std::mem::take(&mut self.pending));
            }
        }
    }
}

/// 在字节切片里找子串（windows 线性扫；响应头最多 64 KiB，够用）。
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
