//! live2d-ai-mod-desk-pet：**桌面透传桌宠**的配置与可观测面（稳定 id `desk-pet`）。
//!
//! # 边界（先读这段，别把它当成窗口实现）
//!
//! 这扇窗**不在本 crate 里**：透传窗仍然住在宿主的
//! `crates/live2d-ai-desktop/src/desk_pet/`（Win32 + `OffscreenRenderer`），
//! 因为主仓缺省 `AVAILABLE_MOD_FACTORIES` 是空表——只有把窗留在宿主，缺省二进制
//! 才能用命令行 `--desk-pet` 开窗。本 crate **不链 Win32 / wgpu /
//! OffscreenRenderer**，也不链接 `user32`，依赖方向只有「Mod → 主仓 `mod-system`」
//! （连 `live2d-ai-runtime` 都用不到：不读密钥、不读 `.env`、不发网络请求）。
//!
//! 表演核心也不进本 Mod：不调用 LLM、不写 `[llm]` / `[tts]`、不接
//! `ModServices.action_tx`（它仍休眠）、不在 Mod 里画皮套、不做口型。口型仍在
//! wasm 的音频时钟里；[state_json] 里的 `voice_active` 只是**一个布尔**，给设置页
//! 看，**不驱动嘴**。
//!
//! # 它做什么
//!
//! 1. 静态 [settings_spec]（四个键，见 [`config`]）：前端按现有 Mod 卡片渲染，
//!    不另起第二套设置页；
//! 2. 一份**与宿主同一张表**的配置解析回落（[`config::DeskPetConfig::from_json`]）：
//!    坏配置只回落该字段，永不 `Err`、永不 panic；
//! 3. 只读状态快照 [state_json]，形状锁死（单测钉住键集合）：
//!
//!    ```json
//!    {
//!      "hit": "opaque",
//!      "opacity": 1.0,
//!      "always_on_top": true,
//!      "height_ratio": 0.75,
//!      "voice_active": false,
//!      "window": { "opened": false, "reason": "host_window" }
//!    }
//!    ```
//!
//! # `window.opened` 为什么恒为 `false`
//!
//! **Mod 不持有 HWND**，也不去桌面进程里查窗——`state_json` 在 web_api 线程上被
//! 调用，查窗会把它阻塞在 HTTP 线程上。窗开没开看宿主日志（`target: "desk_pet"`），
//! 不看这个字段。这里如实报「窗在宿主手里」(`reason: "host_window"`)，不是缺陷。
//!
//! # 缺省态
//!
//! 主仓缺省提交**不**把本 crate 写进 `[workspace.dependencies]`、desktop 依赖或
//! `AVAILABLE_MOD_FACTORIES`（工厂数断言 `mod_count_is_zero` 保持不变），
//! 出厂 `mods.json` 也不启用它。挂载是维护者手动的一步，
//! 见 `docs/architecture/two-repo-mods.md` §4。
//!
//! **不得复用**已删除的旧桌宠 Mod id（宿主 `mods_scan` 的文件夹扫描拒绝表已守着
//! 那一行；这里刻意不把旧 id 字面写进新 crate），也不得从
//! `checkpoint/pre-d1-dormant` 拷回已删 crate。

pub mod config;
/// 桌宠窗子系统（D1 迁移 S2 起）：纯函数层已搬入，Win32 层随 S3。
pub mod pet;
pub mod spec;
/// 独立进程桌宠运行时（S6 / M4）：协议 2 进程包入口，`src/main.rs` 只调它。
pub mod standalone;

/// 协议 2 客户端（S6）：启动上下文 / 握手 / 能力调用 / WS 事件流。
/// 不是公开 API——独立进程入口 [`standalone`] 是唯一消费者。
pub(crate) mod protocol_client;

/// desk-pet 拆分 P0（2026-11-21）：fake host / fake UI driver 测试骨架
///（M1 通用前端宿主能力的 Mod 侧视角回归；P2 迁入 UI 控制器后升级为
/// 控制器单测底座）。仅 `cfg(test)`，无生产行为。
#[cfg(test)]
mod fake_host;

use std::sync::{Arc, RwLock};

use live2d_ai_mod_system::{
    MOD_API_VERSION, ModDescriptor, ModError, ModEventTopic, ModFactory, ModRegistrar, ModRuntime,
    ModServices, ModSettingsSpec, SubscriptionId,
};

pub use config::{
    ALWAYS_ON_TOP_DEFAULT, DeskPetConfig, HEIGHT_RATIO_DEFAULT, HIT_DEFAULT, HitMode,
    OPACITY_DEFAULT,
};
pub use spec::settings_spec;

/// 本 Mod 的静态描述符（稳定 id `desk-pet`；`api_version` 取常量，不手写数字）。
pub const DESCRIPTOR: ModDescriptor = ModDescriptor {
    id: "desk-pet",
    name: "桌面透传桌宠",
    version: "0.1.0",
    // 对齐 Mod 系统 API 版本；不对齐时 host 会把本 Mod 置 Failed（主链不崩）。
    api_version: MOD_API_VERSION,
};

/// `state_json.window.reason`：窗已开（`state_json.window.opened == true`）。
pub const WINDOW_REASON_OPEN: &str = "mod_window";
/// `state_json.window.reason`：本 Mod 已启用但窗没开——毛坯平台（非 Windows）、
/// 宿主 HTTP 未就绪、或皮套包缺失。**如实报原因，不谎称已开**。
pub const WINDOW_REASON_CLOSED: &str = "not_open";

/// `desk-pet` 运行时：持有一份配置快照 + `voice_active` 布尔。
///
/// # 为什么配置是 `Arc<RwLock<_>>` 而不是普通字段
///
/// 配置文件（`mods.json` 的 `mods.desk-pet.config`）由**宿主**读取并交给窗口线程，
/// 本 Mod 只是同一份配置在 Mod 侧的可观测副本。共享句柄让宿主写一次、这里立刻
/// 读得到（[`DeskPetRuntime::config_handle`]），不需要为读一个数字再走一次
/// 事件通道。本 crate 自己**不读文件**。
pub struct DeskPetRuntime {
    services: ModServices,
    config: Arc<RwLock<DeskPetConfig>>,
    /// 宿主交来的**原始** `mods.desk-pet.config` JSON（含 `skin` 等非四键字段）。
    raw_config: serde_json::Value,
    /// `VoiceStarted` 置真、`VoiceEnded` / `shutdown` 置假。**不驱动嘴**。
    voice_active: bool,
    /// `start` 注册的 settings schema（单测与「已就绪」判定用）。
    registered: bool,
    /// 订阅 id（`start` 里由 host 发放）。**仅记录、不在这里取消**：host 停用 / 重启本
    /// Mod 时自己会回收订阅（与模板 crate 及同级 Mod 仓库同形）；本字段留给单测与
    /// 排障读，别把它当成取消句柄。
    subscriptions: Vec<SubscriptionId>,
}

impl DeskPetRuntime {
    /// 用注入的 host services 构造（配置先取合同缺省）。
    pub fn new(services: ModServices) -> Self {
        Self::with_config(services, DeskPetConfig::default())
    }

    /// 用一份**已解析**的配置构造（宿主读 `mods.json` 后用这个）。
    pub fn with_config(services: ModServices, config: DeskPetConfig) -> Self {
        Self::with_config_and_raw(services, config, serde_json::Value::Null)
    }

    /// 连同**原始** config JSON 一起构造（`skin` 等非四键字段从这里读）。
    pub fn with_config_and_raw(
        services: ModServices,
        config: DeskPetConfig,
        raw_config: serde_json::Value,
    ) -> Self {
        Self {
            services,
            config: Arc::new(RwLock::new(config)),
            raw_config,
            voice_active: false,
            registered: false,
            subscriptions: Vec::new(),
        }
    }

    /// 配置共享句柄（宿主侧更新后，[Self::state_json] 立刻反映新值）。
    pub fn config_handle(&self) -> Arc<RwLock<DeskPetConfig>> {
        Arc::clone(&self.config)
    }

    /// 当前配置快照。
    pub fn config(&self) -> DeskPetConfig {
        *self.config.read().unwrap_or_else(|e| e.into_inner())
    }

    /// `voice_active` 当前值（`VoiceStarted` / `VoiceEnded` 翻转它）。
    pub fn voice_active(&self) -> bool {
        self.voice_active
    }

    /// `start` 是否已注册 schema。
    pub fn is_registered(&self) -> bool {
        self.registered
    }
}

impl ModRuntime for DeskPetRuntime {
    fn start(&mut self, registrar: &mut dyn ModRegistrar) -> Result<(), ModError> {
        // 与 ModFactory::settings_spec 逐字段相同的那一份（单测钉住）。
        registrar.register_settings(settings_spec())?;
        for topic in [ModEventTopic::VoiceStarted, ModEventTopic::VoiceEnded] {
            self.subscriptions.push(registrar.subscribe(topic)?);
        }
        self.registered = true;

        // S4：把宿主能力装进进程级槽（窗线程是独立 OS 线程，拿不到 &mut self）。
        pet::caps::install(pet::caps::Caps::from_services(&self.services));
        pet::caps::install_readiness(self.services.readiness.clone());
        // say 走 say_tx（与宿主 SupervisorHandle::say 同一语义）。
        let say_tx = self.services.say_tx.clone();
        pet::caps::install_say(std::sync::Arc::new(move |text: String| say_tx.say(&text)));
        // S4：运行期配置源（宿主已在 create 时把 config 交进来）。
        pet::state::install(self.config(), &self.raw_config);

        let config = self.config();
        self.services.logger.info(&format!(
            "desk-pet Mod 已启动（hit={} opacity={} always_on_top={} height_ratio={}）",
            config.hit.as_str(),
            config.opacity,
            config.always_on_top,
            config.height_ratio
        ));

        // S5：生命周期接管——启用即开窗。
        //
        // **测试目标下不开窗**：单测要验的是「能力注入 / 订阅 / 状态机」，
        // 不需要真 GUI；而真的去开会在 CI 上创建 X/Win32 窗、抢焦点、甚至
        // 因无 DISPLAY 而刷错误日志。`cfg!(test)` 是编译期常量，生产行为不变。
        //
        // 真实开窗路径由 `examples/probe_run_once.rs` 覆盖（外部 `xwininfo` 验证）。
        if cfg!(test) {
            return Ok(());
        }
        match pet::runtime::spawn_pet_thread(config) {
            Ok(()) => self.services.logger.info("desk-pet 窗线程已拉起"),
            Err(e) => {
                // 窗开不出来**不是** Mod 启动失败（旁路纪律：HTTP 服务继续），
                // 但必须如实记 error，并让 state_json 的 reason 说真话。
                self.services
                    .logger
                    .error(&format!("desk-pet 窗未打开：{e}"));
            }
        }
        Ok(())
    }

    /// 只认语音起止；payload 一律不解析（本 Mod 不看内容，只看开始/结束）。
    fn on_event(&mut self, topic: ModEventTopic, payload: &str) -> Result<(), ModError> {
        let _ = payload;
        match topic {
            ModEventTopic::VoiceStarted => self.voice_active = true,
            ModEventTopic::VoiceEnded => self.voice_active = false,
            // 未订阅的主题不该到这里；到了也只记一条 debug，绝不 Err
            // （Err 会让 host 把 Mod 置 Failed，为一个无关事件不值得）。
            other => {
                self.services
                    .logger
                    .info(&format!("desk-pet 收到未订阅的事件：{}", other.as_str()));
            }
        }
        Ok(())
    }

    /// S5：停用即关窗（走现成的 `WM_CLOSE` 退出链，不新造停止协议）。
    fn shutdown(&mut self) -> Result<(), ModError> {
        self.voice_active = false;
        self.registered = false;
        // 关窗失败不是停用失败：窗可能本来就不在（非 Windows / 开窗失败过）。
        let closed = pet::runtime::close_pet();
        self.services.logger.info(&format!(
            "desk-pet Mod 已关闭（窗{}）",
            if closed {
                "已请求关闭"
            } else {
                "本来就没开"
            }
        ));
        Ok(())
    }

    /// 运行时命令入口（S5）：`mode` = 「网页 ↔ 桌宠」切换。
    ///
    /// 参数形状与宿主原 `POST /api/v1/mods/desk-pet` 的 `action=command`
    /// 一致：`{"mode": "web" | "pet"}`。少字段/坏值一律如实报错，
    /// 不静默当成功。
    fn command(
        &mut self,
        command: &str,
        args: &serde_json::Value,
    ) -> Result<serde_json::Value, ModError> {
        match command {
            "mode" => {
                let mode = args.get("mode").and_then(|v| v.as_str());
                let outcome = pet::mode::apply_named(mode);
                if outcome.ok {
                    self.services
                        .logger
                        .info(&format!("desk-pet 模式切换为 {}", outcome.mode.as_str()));
                    Ok(serde_json::json!({
                        "mode": outcome.mode.as_str(),
                        "window_opened": pet::runtime::is_running(),
                    }))
                } else {
                    Err(ModError::Other(
                        outcome.reason.unwrap_or_else(|| "模式切换失败".to_string()),
                    ))
                }
            }
            other => Err(ModError::UnsupportedCommand {
                command: other.to_string(),
            }),
        }
    }

    /// 只读快照：**不写盘、不走网络、不阻塞**（键集合见模块文档，单测锁死）。
    ///
    /// S5：`window.opened` 现在报**真实值**（窗线程活着 = true）。
    fn state_json(&mut self) -> Option<serde_json::Value> {
        let config = self.config();
        let opened = pet::runtime::is_running();
        Some(serde_json::json!({
            "hit": config.hit.as_str(),
            "opacity": json_ratio(config.opacity),
            "always_on_top": config.always_on_top,
            "height_ratio": json_ratio(config.height_ratio),
            "voice_active": self.voice_active,
            "window": window_state_json(opened),
        }))
    }
}

/// `f32` 旋钮 → `state_json` 里的数字（**去掉 f32→f64 展宽噪声**）。
///
/// `json!(0.4_f32)` 会吐出 `0.4000000059604645`：f32 的 0.4 与 f64 的 0.4 不是同一个
/// 数，serde 只是把它无损展宽。合同里的形状是 `0.75` / `1.0` 这种干净数字，前端还要
/// 直接显示，所以这里按 4 位小数取整——比用户旋钮的任何实际粒度都细，且合同里的
/// 全部缺省 / 边界（`0.1` / `0.25` / `0.75` / `0.9` / `1.0`）取整后逐位不变。
pub fn json_ratio(value: f32) -> serde_json::Value {
    let rounded = (f64::from(value) * 10_000.0).round() / 10_000.0;
    serde_json::Number::from_f64(rounded)
        .map(serde_json::Value::Number)
        // 合同范围是 0.1..=1.0 的有限值；真拿到 NaN/Inf 就如实报 null，
        // 绝不 panic（state_json 跑在 web_api 线程上）。
        .unwrap_or(serde_json::Value::Null)
}

/// `state_json.window` 段（`{"opened":…, "reason":…}`）。
///
/// **S5 迁移差异**：迁移前这里恒为 `false` + `host_window`（窗在宿主里，
/// Mod 不持 HWND 也不查窗）。现在窗就在本 Mod 里，于是 `opened` 报真实值：
/// 窗线程活着就是 `true`。`reason` 随之变成 `mod_window` / `not_open`——
/// **不再有 `host_window` 这个值**，那条「如实说明窗在宿主手里」的假话到此为止。
pub fn window_state_json(opened: bool) -> serde_json::Value {
    serde_json::json!({
        "opened": opened,
        "reason": if opened { WINDOW_REASON_OPEN } else { WINDOW_REASON_CLOSED },
    })
}

/// 静态工厂（挂进宿主时注册 `&FACTORY`）。
pub struct DeskPetFactory;

impl ModFactory for DeskPetFactory {
    fn descriptor(&self) -> &'static ModDescriptor {
        &DESCRIPTOR
    }

    /// 静态 schema：本 Mod 还没启用时前端也要能渲染配置表单。
    fn settings_spec(&self) -> Option<ModSettingsSpec> {
        Some(settings_spec())
    }

    fn create(
        &self,
        services: ModServices,
        config: serde_json::Value,
    ) -> Result<Box<dyn ModRuntime>, ModError> {
        // 坏配置**不**是构造失败：from_json 只回落字段，不返回 Err。
        // 原始 JSON 一并存下（`skin` 等非四键字段只从这里读）。
        Ok(Box::new(DeskPetRuntime::with_config_and_raw(
            services,
            DeskPetConfig::from_json(&config),
            config,
        )))
    }
}

/// 工厂单例（宿主写 `&live2d_ai_mod_desk_pet::FACTORY`）。
pub const FACTORY: DeskPetFactory = DeskPetFactory;

/// 单元测试（拆到独立文件：源码文件 ≤500 行的门禁口径与主仓一致）。
#[cfg(test)]
mod tests;
