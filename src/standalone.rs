//! 独立进程桌宠运行时（S6 / M4）：协议 2 进程包的入口。
//!
//! # 它把什么接起来
//!
//! 宿主按协议 2 spawn 本进程并注入启动上下文（DESIGN §1）。本模块按 §4 的顺序
//! 走完一条链，**不重写窗逻辑**——窗、渲染、气泡、穿透、菜单、换肤、语音、
//! OBS 全部复用 `src/pet/`，只是能力来源从宿主进程内句柄换成 HTTP/WS 调用：
//!
//! 1. 读环境并校验（缺变量 / 协议不是 2 → `FAIL`，退出码 2）；
//! 2. stdout 打单独一行 `READY`（协议 1 兼容的就绪判据，宿主等它再发 hello）；
//! 3. `POST hello` 拿 `Welcome`（配置 / 模型目录 / 播放 / 前端快照）；
//! 4. 装 5 条能力 + readiness + say + 运行期配置源 + 前端 hub；
//! 5. **开窗前**查皮套包（模型不可用 → `model_unavailable`，退出码 3）；
//! 6. 拉起窗线程（`pet::run_pet_window`），等它真正把窗建出来；
//! 7. `POST ready`（窗口信息 + 实际装上的能力）；
//! 8. 等：用户关窗 / 宿主 shutdown / 宿主不可达（退出码 4）；
//! 9. 正常关窗 `POST close` 后退出 0。
//!
//! # 退出码约定（DESIGN §4）
//!
//! | 情况 | code | 退出码 |
//! | --- | --- | --- |
//! | 缺环境 / 协议不兼容 | `host_context_missing` / `protocol_incompatible` | 2 |
//! | 窗口失败 / 模型不可用 | `window_failed` / `model_unavailable` | 3 |
//! | 宿主不可达（连续 30s / 401 / hello 连不上） | `host_unreachable` | 4 |
//!
//! # 日志
//!
//! 进程包自己装 tracing subscriber（写 stderr，保留 `target`）；宿主时代这些
//! 事件由宿主进程的 subscriber 收。排障查询 `target: "desk_pet"` 照旧有效。

use std::sync::Arc;
use std::time::{Duration, Instant};

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::{
    FrontendEventHub, ModAppLauncher, ModModelCatalog, ModOwnConfig, ModPlayback,
    ModSpeechRecognizer, ModelCatalog, ModelCatalogEntry, readiness_channel,
};

use crate::config::DeskPetConfig;
use crate::pet;
use crate::protocol_client::{self, HostError, ProtocolClient};

/// 等窗线程把窗真正建出来的上限。首帧要初始化 wgpu 渲染器，慢机也要几秒；
/// 30s 是「确实卡死」的判定线（与 readiness 超时同量级）。
const WINDOW_OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// 关窗收尾的进程级兜底（窗线程自己的 `CLOSE_WAIT` 是 5s）。
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
/// 等关窗 / 停用的轮询粒度。
const POLL: Duration = Duration::from_millis(100);

/// 独立进程入口的失败（携带 DESIGN §4 的稳定 code 与退出码）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StandaloneError {
    code: &'static str,
    message: String,
    exit_code: i32,
}

impl StandaloneError {
    /// 启动上下文 / 协议问题（退出码 2）。
    pub fn context(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            exit_code: 2,
        }
    }

    /// 窗开不出来（退出码 3）。
    pub fn window(message: impl Into<String>) -> Self {
        Self {
            code: protocol::error_code::WINDOW_FAILED,
            message: message.into(),
            exit_code: 3,
        }
    }

    /// 皮套包 / 模型目录不可用（退出码 3）。
    pub fn model(message: impl Into<String>) -> Self {
        Self {
            code: protocol::error_code::MODEL_UNAVAILABLE,
            message: message.into(),
            exit_code: 3,
        }
    }

    /// 宿主不可达（退出码 4）。
    pub fn host_unreachable(message: impl Into<String>) -> Self {
        Self {
            code: protocol::error_code::HOST_UNREACHABLE,
            message: message.into(),
            exit_code: 4,
        }
    }

    /// 稳定 code（进 `FAIL <code>: <message>` 行）。
    pub fn code(&self) -> &'static str {
        self.code
    }

    /// 人话原因。
    pub fn message(&self) -> &str {
        &self.message
    }

    /// 进程退出码（DESIGN §4：2 / 3 / 4）。
    pub fn exit_code(&self) -> i32 {
        self.exit_code
    }
}

/// 独立进程桌宠主流程；成功 = 正常关窗（0）。
///
/// 失败返回 [`StandaloneError`]，由 `main` 打成 `FAIL <code>: <message>` 并以对应
/// 退出码结束。**任何早退路径都先收窗、停事件流**，不留孤儿窗 / 孤儿线程。
pub fn run_standalone() -> Result<(), StandaloneError> {
    init_tracing();

    let context = protocol_client::read_launch_context()
        .map_err(|error| StandaloneError::context(error.code, error.message))?;
    // 宿主判据（协议 1 兼容）：进程 + 协议已就绪。窗口就绪另走 POST ready。
    println!("READY");
    flush_stdout();
    tracing::info!(
        target: "desk_pet",
        mod_id = %context.mod_id,
        mod_version = %context.mod_version,
        instance = context.instance,
        host = %context.host_url,
        "desk-pet 独立进程启动（协议 2）"
    );

    let hub = Arc::new(FrontendEventHub::new());
    pet::install_frontend_hub(Arc::clone(&hub));
    let client = ProtocolClient::new(&context, hub)
        .map_err(|error| StandaloneError::context(error.code, error.message))?;

    let welcome = match client.hello() {
        Ok(welcome) => welcome,
        Err(error) => {
            let mapped = map_host_error(error);
            report_error(&client, mapped.code(), mapped.message());
            return Err(mapped);
        }
    };
    let installed = install_capabilities(&client, &welcome);

    // 5) 模型必须在开窗前查出来：窗线程自己也会报错，但那时用户已经看到
    //    「已启用」；进程包要能如实给 model_unavailable（退出码 3）。
    if let Err(message) = check_model_ready() {
        report_error(&client, protocol::error_code::MODEL_UNAVAILABLE, &message);
        client.stop_stream();
        shutdown_window(&client);
        return Err(StandaloneError::model(message));
    }

    // 6) 开窗（立即返回；窗真建出来才是 ready）。
    let config = DeskPetConfig::from_json(&welcome.config);
    client.start_stream();
    if let Err(message) = pet::run_pet_window(config) {
        report_error(&client, protocol::error_code::WINDOW_FAILED, &message);
        client.stop_stream();
        return Err(StandaloneError::window(format!(
            "宠物窗线程起不来：{message}"
        )));
    }
    if !wait_window_opened(WINDOW_OPEN_TIMEOUT) {
        let message = pet::last_window_error()
            .unwrap_or_else(|| "窗线程未报告窗口已打开（可能已退出）".to_string());
        report_error(&client, protocol::error_code::WINDOW_FAILED, &message);
        client.stop_stream();
        shutdown_window(&client);
        return Err(StandaloneError::window(message));
    }
    let rect = pet::current_window_rect();
    if let Some((x, y, width, height)) = rect {
        tracing::info!(
            target: "desk_pet",
            x,
            y,
            width,
            height,
            "窗口已开（宠物窗）"
        );
    }

    // 窗比 WS 首帧晚开时补一次权威快照：宿主可能正在说话，别让气泡/口型静默。
    let _ = client.resync_frontend();
    let state = client.frontend_state();
    tracing::info!(
        target: "desk_pet",
        last_seq = state.last_seq,
        epoch = state.epoch,
        session = ?state.session,
        turn = ?state.turn,
        voice_active = state.voice_active,
        "就绪时的本地前端态"
    );

    // 7) 功能就绪上报；失败按分类退出（宿主已不可达时不留孤儿窗）。
    if let Err(error) = client.post_ready(window_info(rect), installed) {
        let mapped = map_host_error(error);
        report_error(&client, mapped.code(), mapped.message());
        client.stop_stream();
        shutdown_window(&client);
        return Err(mapped);
    }

    // 8) 等关窗 / 停用 / 宿主不可达。
    loop {
        if let Some(fatal) = client.fatal() {
            tracing::error!(
                target: "desk_pet",
                code = fatal.code,
                message = %fatal.message,
                "宿主不可恢复地不可达，关闭宠物窗并退出"
            );
            report_error(&client, fatal.code, &fatal.message);
            client.stop_stream();
            shutdown_window(&client);
            return Err(StandaloneError::host_unreachable(fatal.message));
        }
        if let Some(reason) = client.shutdown_reason() {
            // 宿主停用本 Mod：关窗、正常退出；close 上报不是必要的（宿主自己知道）。
            tracing::info!(target: "desk_pet", %reason, "宿主停用本 Mod，关闭宠物窗");
            client.stop_stream();
            shutdown_window(&client);
            return Ok(());
        }
        if !pet::is_running() {
            break;
        }
        std::thread::sleep(POLL);
    }

    // 窗线程退出但留下错误（渲染器 / 窗创建中途失败 / panic）：这不是
    // 「用户正常关窗」，要如实报 window_failed 并给退出码 3，而不是报 close 0。
    if let Some(error) = pet::last_window_error() {
        report_error(&client, protocol::error_code::WINDOW_FAILED, &error);
        client.stop_stream();
        return Err(StandaloneError::window(error));
    }

    // 9) 用户/菜单关窗：事件流先停，再如实上报 close。
    client.stop_stream();
    let _ = client.post_close("window_closed");
    tracing::info!(target: "desk_pet", "宠物窗已关闭，桌宠进程退出");
    Ok(())
}

/// 装 tracing subscriber（写 stderr；保留 `target` 供 `target: "desk_pet"` 过滤）。
fn init_tracing() {
    let subscriber = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_target(true)
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO);
    // 单测 / 二次调用时可能已装过：失败不致命，继续用已有的。
    let _ = subscriber.try_init();
}

fn flush_stdout() {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
}

/// 把 `Welcome` 变成进程内的 5 条能力 + readiness + say + 配置源。
///
/// 返回**实际装上**的能力名（ready 上报用）：宿主没授予的、或模型目录为空的，
/// 这里如实不装（能力层会 `disabled`），绝不把「宿主授予了」当成「已可用」。
fn install_capabilities(client: &ProtocolClient, welcome: &protocol::Welcome) -> Vec<String> {
    // 运行期配置源：与宿主时代同一份 JSON（skin 等非四键字段也在这里读）。
    let config = DeskPetConfig::from_json(&welcome.config);
    pet::state::install(config, &welcome.config);

    let granted = |capability: &str| welcome.capabilities.iter().any(|have| have == capability);
    let mut caps = pet::Caps::disabled();
    let mut installed = Vec::new();

    if granted(protocol::capability::PLAYBACK) {
        let client = client.clone();
        caps.playback = ModPlayback::new(move || client.playback());
        installed.push(protocol::capability::PLAYBACK.to_string());
    }
    if granted(protocol::capability::SPEECH) {
        let client = client.clone();
        caps.speech = ModSpeechRecognizer::new(move |request| client.speech_recognize(request));
        installed.push(protocol::capability::SPEECH.to_string());
    }
    if granted(protocol::capability::MODEL_CATALOG)
        && let Some(catalog) = model_catalog(&welcome.model)
    {
        let snapshot = catalog.clone();
        caps.catalog = ModModelCatalog::new(move || Some(snapshot.clone()));
        installed.push(protocol::capability::MODEL_CATALOG.to_string());
    }
    if granted(protocol::capability::OWN_CONFIG) {
        let submit_client = client.clone();
        let status_client = client.clone();
        caps.own_config = ModOwnConfig::new(
            crate::DESCRIPTOR.id,
            move |_mod_id, patch| submit_client.config_patch(patch),
            move |_mod_id| status_client.config_status(),
        );
        installed.push(protocol::capability::OWN_CONFIG.to_string());
    }
    if granted(protocol::capability::APP_LAUNCHER) {
        let client = client.clone();
        caps.launcher = ModAppLauncher::new(move || client.open_session());
        installed.push(protocol::capability::APP_LAUNCHER.to_string());
    }
    pet::install_caps(caps);
    #[cfg(windows)]
    pet::install_shared_draft(client.clone());

    // readiness：hello 成功已经证明宿主 HTTP 在本端口就绪（DESIGN §4）。
    // 窗线程在 `spawn_pet_thread` 里等这个信号；现在直接发布，不等。
    let (readiness, signal) = readiness_channel();
    pet::install_readiness(readiness);
    signal.publish(client.host_port());

    if granted(protocol::capability::SESSION_SAY) {
        let client = client.clone();
        pet::install_say(Arc::new(move |text: String| client.say(&text)));
        installed.push(protocol::capability::SESSION_SAY.to_string());
    }

    // frontend_events 由 ProtocolClient 的单向 WS 流实现（不是 mod-system 的
    // FrontendEvents 句柄）。宿主按 ready.capabilities 判功能就绪，漏报会让
    // 一个真正可用的能力被记成 missing；只要宿主授予就如实计入。
    if granted(protocol::capability::FRONTEND_EVENTS) {
        installed.push(protocol::capability::FRONTEND_EVENTS.to_string());
    }

    let missing = protocol::missing_required(&welcome.capabilities);
    if !missing.is_empty() {
        let message = format!("宿主未授予能力：{}", missing.join(", "));
        tracing::warn!(target: "desk_pet", %message, "按缺失项如实降级（不伪造能力）");
        report_error(
            client,
            protocol::error_code::CAPABILITY_UNAVAILABLE,
            &message,
        );
    }
    installed
}

/// `ModelCatalogInfo`（协议形状）→ mod-system 的 `ModelCatalog`（能力形状）。
/// 根为空视为能力不可用（不猜路径）——开窗前会被 `model_unavailable` 拦下。
fn model_catalog(info: &protocol::ModelCatalogInfo) -> Option<ModelCatalog> {
    if info.root.trim().is_empty() {
        return None;
    }
    Some(ModelCatalog {
        root: std::path::PathBuf::from(&info.root),
        builtin_rel_path: info.builtin_rel_path.clone(),
        entries: info
            .entries
            .iter()
            .map(|entry| ModelCatalogEntry {
                name: entry.name.clone(),
                rel_path: entry.rel_path.clone(),
            })
            .collect(),
    })
}

/// 开窗前查当前皮肤 / 出厂皮套是否存在。
fn check_model_ready() -> Result<(), String> {
    model_ready_verdict(pet::model_path())
}

/// [`check_model_ready`] 的纯判定（单测不用装进程级能力，也不碰全局态）。
fn model_ready_verdict(path: Option<std::path::PathBuf>) -> Result<(), String> {
    let Some(path) = path else {
        return Err("模型目录能力不可用（宿主未授予 model_catalog 或模型根为空）".to_string());
    };
    if !path.is_file() {
        return Err(format!("皮套包不存在（{}）", path.display()));
    }
    tracing::info!(target: "desk_pet", model = %path.display(), "皮套包检查通过");
    Ok(())
}

/// 等窗线程真正把窗建出来（线程退出而窗口没开 = 失败）。
fn wait_window_opened(timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pet::window_opened() {
            return true;
        }
        if !pet::is_running() {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    pet::window_opened()
}

/// 关窗并等线程收尾（尽力而为；关不掉的窗由进程退出兜底）。
fn shutdown_window(client: &ProtocolClient) {
    let _ = pet::close_pet();
    let deadline = Instant::now() + CLOSE_TIMEOUT;
    while pet::is_running() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    client.stop_stream();
}

/// 失败上报（best-effort：宿主不可达时上报本身也会失败，只记日志）。
fn report_error(client: &ProtocolClient, code: &str, message: &str) {
    let report = protocol::ErrorReport {
        code: code.to_string(),
        message: message.to_string(),
        retryable: false,
    };
    if !client.post_error(&report) {
        tracing::warn!(target: "desk_pet", code, "失败上报未能送达宿主（宿主可能已不可达）");
    }
}

/// ready 的窗口段：只报**已知**信息（标题由窗代码留空，几何来自窗线程诊断槽）。
fn window_info(rect: Option<(i32, i32, i32, i32)>) -> protocol::WindowInfo {
    protocol::WindowInfo {
        opened: true,
        title: None,
        width: rect.map(|(_, _, width, _)| width),
        height: rect.map(|(_, _, _, height)| height),
        coverage: None,
    }
}

/// `HostError` → 进程退出错误（DESIGN §4 的退出码映射）。
fn map_host_error(error: HostError) -> StandaloneError {
    match error {
        HostError::Unreachable(message) => StandaloneError::host_unreachable(message),
        HostError::Protocol(message) => {
            StandaloneError::context(protocol::error_code::PROTOCOL_INCOMPATIBLE, message)
        }
        HostError::Declined { code, message } => StandaloneError::context(
            protocol::error_code::BAD_REQUEST,
            format!("宿主拒绝（{code}）：{message}"),
        ),
    }
}

/// 单元测试（独立文件：源码 ≤500 行的门禁口径）。
#[cfg(test)]
#[path = "standalone_tests.rs"]
mod tests;
