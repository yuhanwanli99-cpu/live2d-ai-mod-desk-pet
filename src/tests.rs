//! `desk-pet` 的单元测试（`lib.rs` 末尾 `#[cfg(test)] mod tests;` 引入）。
//!
//! 覆盖计划 rc.1 要求的最小集合：工厂可构造、`start` 成功、静态 spec 与 `start`
//! 注册的 spec 相同、坏 config 回落、`state_json` 键集合与 `window.reason`、
//! `VoiceStarted` / `VoiceEnded` 翻转布尔、`api_version` 用常量。

use super::*;
use std::sync::Mutex;

use serde_json::{Value, json};

/// 记录 register_settings / subscribe / unsubscribe 的测试注册器。
#[derive(Default)]
struct RecordingRegistrar {
    specs: Vec<ModSettingsSpec>,
    topics: Vec<ModEventTopic>,
    unsubscribed: Vec<SubscriptionId>,
    next_id: u64,
}

impl ModRegistrar for RecordingRegistrar {
    fn register_settings(&mut self, spec: ModSettingsSpec) -> Result<(), ModError> {
        self.specs.push(spec);
        Ok(())
    }
    fn subscribe(&mut self, topic: ModEventTopic) -> Result<SubscriptionId, ModError> {
        self.next_id += 1;
        self.topics.push(topic);
        Ok(SubscriptionId(self.next_id))
    }
    fn unsubscribe(&mut self, id: SubscriptionId) -> Result<(), ModError> {
        self.unsubscribed.push(id);
        Ok(())
    }
}

/// 收集日志的宿主服务（logger 写进共享 Vec，其它能力给无害实现）。
fn services() -> (ModServices, Arc<Mutex<Vec<String>>>) {
    let logs = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&logs);
    let services = ModServices::new(
        live2d_ai_mod_system::ModActionSender::new(|_| false),
        live2d_ai_mod_system::SaySender::new(|_| true),
        live2d_ai_mod_system::ModEventSender::new(|_, _| true),
        live2d_ai_mod_system::ModLogger::new(move |level, msg| {
            sink.lock().unwrap().push(format!("{level}: {msg}"));
        }),
    );
    (services, logs)
}

fn started_runtime(config: Value) -> DeskPetRuntime {
    let (services, _logs) = services();
    let mut rt = DeskPetRuntime::with_config(services, DeskPetConfig::from_json(&config));
    let mut reg = RecordingRegistrar::default();
    rt.start(&mut reg).expect("start 应成功");
    rt
}

fn state(rt: &mut DeskPetRuntime) -> Value {
    rt.state_json().expect("desk-pet 必须公开 state_json")
}

#[test]
fn descriptor_uses_the_api_version_constant_and_the_desk_pet_id() {
    assert_eq!(DESCRIPTOR.api_version, MOD_API_VERSION);
    assert_eq!(DESCRIPTOR.id, "desk-pet");
    assert!(!DESCRIPTOR.name.is_empty());
    assert_eq!(DESCRIPTOR.version, env!("CARGO_PKG_VERSION"));
}

#[test]
fn factory_creates_a_runtime() {
    let (services, _logs) = services();
    let rt: Box<dyn ModRuntime> = FACTORY
        .create(services, json!({}))
        .expect("create 应成功（坏配置也不是错误）");
    drop(rt);
}

#[test]
fn factory_static_spec_equals_the_module_spec() {
    let from_factory = FACTORY.settings_spec().expect("必须提供静态 schema");
    assert_eq!(from_factory, settings_spec());
}

#[test]
fn start_registers_the_same_spec_and_subscribes_only_voice_topics() {
    let (services, _logs) = services();
    let mut rt = DeskPetRuntime::new(services);
    let mut reg = RecordingRegistrar::default();
    rt.start(&mut reg).expect("start 应成功");

    assert!(rt.is_registered());
    assert_eq!(reg.specs.len(), 1, "应注册一份 settings schema");
    assert_eq!(
        reg.specs[0],
        settings_spec(),
        "start 注册的 schema 必须与静态 spec 逐字段相同"
    );
    assert!(reg.specs[0].validate().is_ok(), "字段 key 必须唯一");
    assert_eq!(
        reg.topics,
        vec![ModEventTopic::VoiceStarted, ModEventTopic::VoiceEnded],
        "只订阅语音起止（不订阅主链事件）"
    );
}

#[test]
fn create_parses_a_good_config() {
    let (services, _logs) = services();
    let mut rt = FACTORY
        .create(
            services,
            json!({
                "hit": "through",
                "opacity": 0.5,
                "always_on_top": false,
                "height_ratio": 0.4,
            }),
        )
        .expect("create 应成功");
    let snapshot = rt.state_json().expect("有 state_json");
    assert_eq!(snapshot["hit"], json!("through"));
    assert_eq!(snapshot["opacity"], json!(0.5));
    assert_eq!(snapshot["always_on_top"], json!(false));
    assert_eq!(snapshot["height_ratio"], json!(0.4));
}

#[test]
fn create_falls_back_on_bad_config_without_failing() {
    // 非对象 / 未知键 / 未知字符串 / 坏类型 / 越界：一律回落，不 Err。
    for bad in [
        json!(null),
        json!([]),
        json!("opaque"),
        json!({"hit": "click", "opacity": "0.5", "always_on_top": "no", "height_ratio": null}),
        json!({"opacity": 9.0, "height_ratio": 0.0}),
    ] {
        let (services, _logs) = services();
        let mut rt = FACTORY
            .create(services, bad.clone())
            .unwrap_or_else(|e| panic!("坏配置不得导致 create 失败：{bad} → {e}"));
        let snapshot = rt.state_json().expect("有 state_json");
        let expected = DeskPetConfig::from_json(&bad);
        assert_eq!(snapshot["hit"], json!(expected.hit.as_str()), "{bad}");
        assert_eq!(snapshot["always_on_top"], json!(expected.always_on_top));
        // opacity 永不为 0（钳到下界 0.1）。
        let opacity = snapshot["opacity"].as_f64().expect("opacity 是数字");
        assert!(opacity >= 0.1, "opacity 不得为 0：{bad} → {opacity}");
    }
}

#[test]
fn state_json_uses_the_locked_key_set() {
    let mut rt = started_runtime(json!({}));
    let snapshot = state(&mut rt);
    let object = snapshot.as_object().expect("state_json 必须是对象");
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        vec![
            "always_on_top",
            "height_ratio",
            "hit",
            "opacity",
            "voice_active",
            "window"
        ],
        "state_json 键集合锁死（新增字段要同步改这条断言与模块文档）"
    );
    let window = snapshot["window"].as_object().expect("window 是对象");
    let mut window_keys: Vec<&str> = window.keys().map(String::as_str).collect();
    window_keys.sort_unstable();
    assert_eq!(window_keys, vec!["opened", "reason"]);
}

/// **S5 反转了这条断言的方向**；**S-Linux 又改了它的取法**。
///
/// 历史：迁移前本仓不持 HWND，`state_json` 恒报 `opened: false` +
/// `reason: "host_window"`——那时那是**如实**的。窗搬进本 Mod 后，同一个字段
/// 必须报**真实**窗态，`host_window` 这个值随之消失。
///
/// S-Linux 之后：`start()` 在 Linux 上**真的会把窗开起来**，于是单测里
/// `opened` 取决于「此刻线程是否活着」——那是一个**时序相关**的值，
/// 断言它等于某个固定布尔就是脆的（先跑就跑得过、慢一点就失败）。
///
/// 所以拆成两件事分开测：
/// 1. **纯函数**：`window_state_json` 两个方向都正确、且绝不回 `host_window`；
/// 2. **接线**：`state_json` 的 `opened` 必须与 `runtime::is_running()` **一致**
///    （不假设它是什么，只要求两者不打架）。
#[test]
fn state_json_reports_the_real_window_state_not_a_placeholder() {
    let mut rt = started_runtime(json!({}));
    let snapshot = state(&mut rt);
    // 接线一致性：state_json 报的必须就是窗线程的真实状态。
    assert_eq!(
        snapshot["window"]["opened"],
        json!(crate::pet::runtime::is_running()),
        "state_json.window.opened 必须与 runtime::is_running() 一致"
    );
    // reason 与 opened 必须自洽（不可能 opened=true 却报 not_open）。
    let opened = snapshot["window"]["opened"]
        .as_bool()
        .expect("opened 是 bool");
    let expected_reason = if opened {
        WINDOW_REASON_OPEN
    } else {
        WINDOW_REASON_CLOSED
    };
    assert_eq!(snapshot["window"]["reason"], json!(expected_reason));
    // 纯函数那条路：两个方向都要对，且**绝不**再出现 host_window。
    assert_eq!(window_state_json(false)["opened"], json!(false));
    assert_eq!(
        window_state_json(false)["reason"],
        json!(WINDOW_REASON_CLOSED)
    );
    assert_eq!(window_state_json(true)["opened"], json!(true));
    assert_eq!(window_state_json(true)["reason"], json!(WINDOW_REASON_OPEN));
    assert_ne!(WINDOW_REASON_OPEN, "host_window");
    assert_ne!(WINDOW_REASON_CLOSED, "host_window");
}

#[test]
fn state_json_reports_contract_defaults_for_an_empty_config() {
    let mut rt = started_runtime(json!({}));
    let snapshot = state(&mut rt);
    assert_eq!(snapshot["hit"], json!("opaque"));
    assert_eq!(snapshot["opacity"], json!(1.0));
    assert_eq!(snapshot["always_on_top"], json!(true));
    assert_eq!(snapshot["height_ratio"], json!(0.75));
    assert_eq!(snapshot["voice_active"], json!(false));
}

#[test]
fn voice_events_flip_the_boolean_and_shutdown_resets_it() {
    let mut rt = started_runtime(json!({}));
    assert!(!rt.voice_active());

    rt.on_event(ModEventTopic::VoiceStarted, "{}").unwrap();
    assert!(rt.voice_active());
    assert_eq!(state(&mut rt)["voice_active"], json!(true));

    // 重复的开始事件不改变语义（幂等）。
    rt.on_event(ModEventTopic::VoiceStarted, "{}").unwrap();
    assert!(rt.voice_active());

    rt.on_event(ModEventTopic::VoiceEnded, "{}").unwrap();
    assert!(!rt.voice_active());
    assert_eq!(state(&mut rt)["voice_active"], json!(false));

    rt.on_event(ModEventTopic::VoiceStarted, "{}").unwrap();
    rt.shutdown().unwrap();
    assert!(!rt.voice_active(), "shutdown 必须复位 voice_active");
    assert!(!rt.is_registered());
    assert_eq!(state(&mut rt)["voice_active"], json!(false));
}

#[test]
fn unrelated_events_do_not_fail_the_mod() {
    // Err 会让 host 把 Mod 置 Failed——为一个没订阅的主题不值得。
    let mut rt = started_runtime(json!({}));
    for topic in ModEventTopic::ALL {
        rt.on_event(*topic, "{}").expect("任何事件都不得 Err");
    }
    assert!(!rt.voice_active(), "其它主题不得翻转 voice_active");
}

#[test]
fn state_json_does_not_touch_voice_or_config_and_is_repeatable() {
    let mut rt = started_runtime(json!({"hit": "window"}));
    let first = state(&mut rt);
    let second = state(&mut rt);
    assert_eq!(first, second, "state_json 是只读快照，连读两次必须相同");
}

#[test]
fn host_side_config_updates_are_visible_in_state_json() {
    // 宿主读文件 → 写共享句柄 → Mod 侧快照立刻反映（不需要事件通道）。
    let mut rt = started_runtime(json!({}));
    assert_eq!(state(&mut rt)["hit"], json!("opaque"));
    {
        let handle = rt.config_handle();
        let mut guard = handle.write().unwrap();
        *guard = DeskPetConfig::from_json(&json!({"hit": "through", "height_ratio": 0.4}));
    }
    let snapshot = state(&mut rt);
    assert_eq!(snapshot["hit"], json!("through"));
    assert_eq!(snapshot["height_ratio"], json!(0.4));
    assert_eq!(rt.config().hit, HitMode::Through);
}

#[test]
fn start_logs_the_effective_config() {
    let (services, logs) = services();
    let mut rt = DeskPetRuntime::with_config(
        services,
        DeskPetConfig::from_json(&json!({"hit": "through"})),
    );
    let mut reg = RecordingRegistrar::default();
    rt.start(&mut reg).unwrap();
    let lines = logs.lock().unwrap().clone();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("desk-pet Mod 已启动") && line.contains("hit=through")),
        "启动日志应带上生效配置：{lines:?}"
    );
}
// ─────────────────────────────────────────────────────────────────────────
// D2（2026-11-25）：`unsafe_code` 收窄策略的**可失败**守卫。
//
// 裁决是「保留 deny、按文件收窄」，不是「整条删除」。这条测试把白名单钉死：
// 谁想放宽，必须改 `ALLOWED_UNSAFE_FILES` 并在 PR 里说明——那一行 diff 就是评审点。
// 它也让「顺手给某个普通文件加 `#![allow(unsafe_code)]`」立刻变红。
// ─────────────────────────────────────────────────────────────────────────

/// 允许写 `#![allow(unsafe_code)]` 的文件（与 `Cargo.toml` 的注释清单逐条对应）。
///
/// **S3 补齐（2026-11-25）**：迁移把 5 个 Windows 边界文件带进来了，它们也都
/// 需要裸调用（GDI 文字栅格 `bubble_text`、会话框 `chat`、右键菜单 `menu`、
/// 帧编排 `companion`、HWND 槽 `runtime`）。守卫第一次扩展到 `src/pet/`
/// 时就把这 5 个**抓了出来**——原来那份名单是按「宿主时代的四个文件」写的，
/// 不完整。这不是放宽，是补全：每一行都有对应的 Windows API 调用理由。
const ALLOWED_UNSAFE_FILES: &[&str] = &[
    // 宿主时代就在名单里的四个（顶层残留，S6 删除）
    "win32.rs",
    "window.rs",
    "hit.rs",
    "talk_win.rs",
    // 迁移后的实际位置
    "pet/win32.rs",
    "pet/window.rs",
    "pet/hit.rs",
    "pet/talk_win.rs",
    // S3 补齐：同样是 Win32 边界，只是当初那四个名字没覆盖到
    "pet/bubble_text.rs",
    "pet/chat.rs",
    "pet/menu.rs",
    "pet/companion.rs",
    "pet/runtime.rs",
];

/// 仓库内的全部 `src/**/*.rs` 清单（编译期嵌入，避免测试依赖运行期目录遍历）。
///
/// **S2 起必须覆盖 `src/pet/`**：那是桌宠窗代码的新家。守卫只扫顶层文件时，
/// 谁往 `src/pet/` 里塞一个 `#![allow(unsafe_code)]` 都不会变红——那等于白设。
/// 新增文件记得往这里加一行（`include_str!` 缺失会在编译期就报错，不会静默漏掉）。
fn src_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("lib.rs", include_str!("lib.rs")),
        ("config.rs", include_str!("config.rs")),
        ("spec.rs", include_str!("spec.rs")),
        ("fake_host.rs", include_str!("fake_host.rs")),
        ("tests.rs", include_str!("tests.rs")),
        // ── src/pet/（D1 迁移） ──
        ("pet/mod.rs", include_str!("pet/mod.rs")),
        ("pet/bridge.rs", include_str!("pet/bridge.rs")),
        ("pet/bubble.rs", include_str!("pet/bubble.rs")),
        ("pet/bubble_layout.rs", include_str!("pet/bubble_layout.rs")),
        ("pet/bubble_text.rs", include_str!("pet/bubble_text.rs")),
        ("pet/bubble_tests.rs", include_str!("pet/bubble_tests.rs")),
        ("pet/caps.rs", include_str!("pet/caps.rs")),
        ("pet/capture.rs", include_str!("pet/capture.rs")),
        ("pet/chat.rs", include_str!("pet/chat.rs")),
        ("pet/chat_history.rs", include_str!("pet/chat_history.rs")),
        ("pet/chat_layout.rs", include_str!("pet/chat_layout.rs")),
        ("pet/companion.rs", include_str!("pet/companion.rs")),
        ("pet/hit.rs", include_str!("pet/hit.rs")),
        ("pet/live.rs", include_str!("pet/live.rs")),
        ("pet/manifest.rs", include_str!("pet/manifest.rs")),
        ("pet/menu.rs", include_str!("pet/menu.rs")),
        ("pet/menu_state.rs", include_str!("pet/menu_state.rs")),
        (
            "pet/menu_state_tests.rs",
            include_str!("pet/menu_state_tests.rs"),
        ),
        ("pet/mode.rs", include_str!("pet/mode.rs")),
        ("pet/runtime.rs", include_str!("pet/runtime.rs")),
        ("pet/skin.rs", include_str!("pet/skin.rs")),
        ("pet/state.rs", include_str!("pet/state.rs")),
        ("pet/talk.rs", include_str!("pet/talk.rs")),
        ("pet/talk_tests.rs", include_str!("pet/talk_tests.rs")),
        ("pet/talk_win.rs", include_str!("pet/talk_win.rs")),
        ("pet/win32.rs", include_str!("pet/win32.rs")),
        ("pet/window.rs", include_str!("pet/window.rs")),
    ]
}

/// 剥掉行注释：说明文字里会出现被禁止的标识符（本文件就是活例子）。
fn strip_comments(src: &str) -> String {
    src.lines()
        .map(|l| match l.find("//") {
            Some(i) if !l[..i].contains('"') => &l[..i],
            _ => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn unsafe_allow_is_restricted_to_the_win32_boundary_files() {
    let mut offenders = Vec::new();
    for (name, src) in src_files() {
        let code = strip_comments(src);
        if !code.contains(concat!("allow(unsafe", "_code)")) {
            continue;
        }
        if !ALLOWED_UNSAFE_FILES.contains(&name) {
            offenders.push(name);
        }
    }
    assert!(
        offenders.is_empty(),
        "这些文件不在 un{} 白名单里却开了 allow(un{}_code)：{offenders:?}。\
         授权范围只能是 Win32 绑定与窗口策略那几个文件（见 Cargo.toml 的 [lints.rust] 注释）",
        "safe",
        "safe"
    );
}

#[test]
fn crate_keeps_unsafe_deny_at_the_manifest_level() {
    // deny 必须在 manifest 里保持：收窄是靠逐文件 allow，不是把 deny 改掉。
    let manifest = include_str!("../Cargo.toml");
    assert!(
        manifest.contains(concat!("unsafe_code = ", "\"deny\"")),
        "Cargo.toml 的 [lints.rust] unsafe_code 必须保持 deny——\
         迁移带来的 unsafe 只允许用逐文件 allow 收窄，不得整条删除"
    );
}

#[test]
fn plain_logic_files_stay_unsafe_free() {
    // 纯逻辑 / 配置 / 测试替身：一行 unsafe 都不许有。
    for (name, src) in src_files() {
        if ALLOWED_UNSAFE_FILES.contains(&name) {
            continue;
        }
        // 本文件自己会提到这些标识符：剥注释 + 按空白拆词后只认真正的关键字用法。
        let code = strip_comments(src);
        let has_unsafe_block =
            code.contains(concat!("unsafe", " {")) || code.contains(concat!("unsafe", " fn"));
        assert!(!has_unsafe_block, "{name} 是纯逻辑文件，不得出现 unsafe");
    }
}
