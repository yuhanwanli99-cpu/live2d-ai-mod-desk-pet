//! 协议 2 启动上下文：读进程环境并**分类**校验（S6，DESIGN §1）。
//!
//! 与协议 crate 的 `LaunchContext::from_env` 同语义，但保留失败分类（缺变量 /
//! 协议不兼容是两种 code），并补一条 from_env 不做的红线：宿主地址必须是本机
//! 回环——否则 Bearer 令牌会被发到 loopback 之外。
//!
//! 校验逻辑写成接收 lookup 闭包的纯函数，单测不用改进程环境（Rust 2024 的
//! `set_var` 是 unsafe，而本文件不在 unsafe 白名单里）。

use live2d_ai_mod_protocol as protocol;

/// 启动上下文校验失败（DESIGN §1：缺变量 / 协议不是 2 一律 FAIL，退出码 2）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchError {
    /// 稳定 code（进 `FAIL <code>: <message>` 行）。
    pub code: &'static str,
    pub message: String,
}

/// 读进程环境并校验启动上下文。
///
/// 与协议 crate 的 `LaunchContext::from_env` 同语义，但**保留失败分类**：
/// 「缺变量」与「协议不是 2」是两种 code，宿主与排障都需要区分。另外补两条
/// from_env 不做的红线检查（DESIGN §1/§2）：地址必须是本机回环。
pub fn read_launch_context() -> Result<protocol::LaunchContext, LaunchError> {
    validate_context(|key| std::env::var(key).ok())
}

/// 纯函数版的上下文校验（测试注入替身，不碰进程环境）。
pub(super) fn validate_context(
    get: impl Fn(&str) -> Option<String>,
) -> Result<protocol::LaunchContext, LaunchError> {
    let missing = |key: &str| LaunchError {
        code: protocol::error_code::HOST_CONTEXT_MISSING,
        message: format!("缺少环境变量 {key}（协议 2 进程包必须由宿主启动）"),
    };
    let required = |key: &str| {
        get(key)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| missing(key))
    };
    let protocol_raw = required(protocol::env::PROTOCOL)?;
    if !protocol::is_capability_protocol(&protocol_raw) {
        return Err(LaunchError {
            code: protocol::error_code::PROTOCOL_INCOMPATIBLE,
            message: protocol::incompatible_message(&protocol_raw),
        });
    }
    let host_url = required(protocol::env::HOST_URL)?;
    let token = required(protocol::env::TOKEN)?;
    let mod_id = required(protocol::env::MOD_ID)?;
    let mod_version = required(protocol::env::MOD_VERSION)?;
    let instance = required(protocol::env::INSTANCE)?
        .parse::<u64>()
        .map_err(|e| LaunchError {
            code: protocol::error_code::HOST_CONTEXT_MISSING,
            message: format!("环境变量 {} 不是整数：{e}", protocol::env::INSTANCE),
        })?;
    let context = protocol::LaunchContext {
        host_url,
        token,
        mod_id,
        mod_version,
        protocol: protocol_raw,
        instance,
    };
    let (host, _port) = context.host_and_port().map_err(|message| LaunchError {
        code: protocol::error_code::HOST_CONTEXT_MISSING,
        message,
    })?;
    if !is_loopback(&host) {
        return Err(LaunchError {
            code: protocol::error_code::HOST_CONTEXT_MISSING,
            message: format!(
                "宿主地址 {host:?} 不是本机回环：拒绝把 Bearer 令牌发到 loopback 之外"
            ),
        });
    }
    Ok(context)
}

/// 只接受 loopback（DESIGN §2：宿主只在 loopback 监听；令牌不得外发）。
pub(super) fn is_loopback(host: &str) -> bool {
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => host.eq_ignore_ascii_case("localhost"),
    }
}
