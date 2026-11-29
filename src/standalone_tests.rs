//! standalone 的单测：退出码 / 错误分类 / 模型目录转换 / 开窗前模型检查 / 能力降级。
//!
//! 不测 `run_standalone` 全流程：那要真窗口 + 真宿主，属于 M4 真机验收（由 lead
//! 的跨进程 fake host 复验）。这里钉的是**纯判定**：把 DESIGN §4 的退出码映射、
//! 「模型必须先验」和「没授予的能力不伪造」固定住。

use std::sync::Arc;

use live2d_ai_mod_protocol as protocol;
use live2d_ai_mod_system::FrontendEventHub;

use super::*;
use crate::protocol_client::{HostError, ProtocolClient};

#[test]
fn error_codes_and_exit_codes_follow_design_section_4() {
    let context = StandaloneError::context("host_context_missing", "缺变量");
    assert_eq!(context.code(), "host_context_missing");
    assert_eq!(context.exit_code(), 2);

    let window = StandaloneError::window("窗开不出来");
    assert_eq!(window.code(), protocol::error_code::WINDOW_FAILED);
    assert_eq!(window.exit_code(), 3);

    let model = StandaloneError::model("皮套包没了");
    assert_eq!(model.code(), protocol::error_code::MODEL_UNAVAILABLE);
    assert_eq!(model.exit_code(), 3);

    let host = StandaloneError::host_unreachable("30s 连不上");
    assert_eq!(host.code(), protocol::error_code::HOST_UNREACHABLE);
    assert_eq!(host.exit_code(), 4);
}

#[test]
fn host_errors_map_to_the_right_exit_codes() {
    let unreachable = map_host_error(HostError::Unreachable("conn refused".into()));
    assert_eq!(unreachable.code(), protocol::error_code::HOST_UNREACHABLE);
    assert_eq!(unreachable.exit_code(), 4);

    let protocol_error = map_host_error(HostError::Protocol("协议不兼容".into()));
    assert_eq!(
        protocol_error.code(),
        protocol::error_code::PROTOCOL_INCOMPATIBLE
    );
    assert_eq!(protocol_error.exit_code(), 2);

    let declined = map_host_error(HostError::Declined {
        code: "bad_request".into(),
        message: "mod_id 不符".into(),
    });
    assert_eq!(declined.code(), protocol::error_code::BAD_REQUEST);
    assert_eq!(declined.exit_code(), 2);
    assert!(
        declined.message().contains("mod_id"),
        "{}",
        declined.message()
    );
}

#[test]
fn model_catalog_info_maps_entries_and_rejects_an_empty_root() {
    assert!(
        model_catalog(&protocol::ModelCatalogInfo::default()).is_none(),
        "空根 = 能力不可用（不猜路径）"
    );
    let info = protocol::ModelCatalogInfo {
        root: "/tmp/live2d-models".to_string(),
        builtin_rel_path: "bai/runtime/bai.model3.json".to_string(),
        entries: vec![protocol::ModelEntryInfo {
            name: "bai".to_string(),
            rel_path: "bai/runtime/bai.model3.json".to_string(),
        }],
    };
    let catalog = model_catalog(&info).expect("合法目录应转换");
    assert_eq!(catalog.root, std::path::PathBuf::from("/tmp/live2d-models"));
    assert_eq!(catalog.builtin_rel_path, "bai/runtime/bai.model3.json");
    assert_eq!(catalog.entries.len(), 1);
    assert_eq!(catalog.entries[0].name, "bai");
}

#[test]
fn model_check_requires_a_real_model3_file() {
    let dir =
        std::env::temp_dir().join(format!("desk-pet-standalone-model-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("bai/runtime")).expect("建临时目录");
    let model = dir.join("bai/runtime/bai.model3.json");

    assert!(model_ready_verdict(None).is_err(), "没有目录能力 = 不可用");
    assert!(
        model_ready_verdict(Some(model.clone())).is_err(),
        "文件不存在 = 不可用"
    );
    std::fs::write(&model, b"{}").expect("写临时模型");
    assert!(
        model_ready_verdict(Some(model.clone())).is_ok(),
        "存在即通过（内容由渲染器再校验）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn window_info_only_reports_known_geometry() {
    let info = window_info(Some((10, 20, 540, 810)));
    assert!(info.opened);
    assert_eq!(info.width, Some(540));
    assert_eq!(info.height, Some(810));
    assert_eq!(info.title, None, "窗代码没设标题，就不编一个");

    let unknown = window_info(None);
    assert!(
        unknown.opened,
        "ready 表示「窗就是开着」，几何未知不等于窗没开"
    );
    assert_eq!(unknown.width, None);
    assert_eq!(unknown.height, None);
}

#[test]
fn install_capabilities_degrades_honestly_when_nothing_is_granted() {
    // 碰进程级能力槽 / 配置源：与其它读写全局态的测试串行。
    let _guard = crate::pet::test_guard();
    let welcome = protocol::Welcome {
        protocol: "2".to_string(),
        host_version: "test".to_string(),
        mod_id: "desk-pet".to_string(),
        session_id: String::new(),
        capabilities: Vec::new(),
        event_seq: 0,
        epoch: 0,
        config: serde_json::json!({}),
        model: protocol::ModelCatalogInfo::default(),
        playback: protocol::PlaybackSnapshot::default(),
        frontend: protocol::FrontendSnapshotInfo::default(),
    };
    let context = protocol::LaunchContext {
        host_url: "http://127.0.0.1:9".to_string(),
        token: "t".to_string(),
        mod_id: "desk-pet".to_string(),
        mod_version: "1".to_string(),
        protocol: "2".to_string(),
        instance: 1,
    };
    let client = ProtocolClient::new(&context, Arc::new(FrontendEventHub::new()))
        .expect("loopback 上下文应可构造");
    let installed = install_capabilities(&client, &welcome);
    assert!(
        installed.is_empty(),
        "宿主没授予能力就不能在 ready 里报任何可用能力：{installed:?}"
    );
    let caps = crate::pet::caps::get();
    assert!(!caps.playback.enabled());
    assert!(!caps.speech.enabled());
    assert!(!caps.catalog.enabled());
    assert!(!caps.own_config.enabled());
    assert!(!caps.launcher.enabled());
}
