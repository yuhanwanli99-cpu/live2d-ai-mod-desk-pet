//! Linux 开窗的**真实**验证（需要 X 服务器，故默认被忽略）。
//!
//! # 为什么单列一个测试文件
//!
//! `state_json_reports_the_real_window_state_not_a_placeholder` 只能验「接线一致」，
//! 不能验「窗真的开了」——后者需要真 X 服务器。这类测试如果默认跑，CI（无 DISPLAY）
//! 会红；如果完全不写，就只剩 `examples/` 里手工跑的探针，等于没有回归。
//!
//! 折中：`#[ignore]` + 显式环境变量开关。跑法：
//!
//! ```bash
//! DESK_PET_X11_E2E=1 cargo test --offline --lib x11_opens_a_real_window -- --ignored --nocapture
//! ```
//!
//! # 判据是**外部观察**，不是自报
//!
//! 不看日志、不看 `is_running()`，而是在 X 服务器上查有没有名为
//! `live2d-ai-desk-pet` 的窗。日志可以写错，X 服务器上的窗不能。

#![cfg(target_os = "linux")]

use std::path::PathBuf;
use std::process::Command;

use live2d_ai_mod_system::{
    ModAppLauncher, ModModelCatalog, ModOwnConfig, ModPlayback, ModSpeechRecognizer, ModelCatalog,
    ModelCatalogEntry, PlaybackReading, readiness_channel,
};

use crate::config::DeskPetConfig;

/// 装一套最小可用能力（模型目录由调用方给定，见 `DESK_PET_MODEL_ROOT`）。
fn install_minimal_caps(model_root: &str) {
    let root = model_root.to_string();
    let catalog = ModModelCatalog::new(move || {
        Some(ModelCatalog {
            root: PathBuf::from(&root),
            builtin_rel_path: "bai/runtime/bai.model3.json".to_string(),
            entries: vec![ModelCatalogEntry {
                name: "bai".to_string(),
                rel_path: "bai/runtime/bai.model3.json".to_string(),
            }],
        })
    });
    crate::pet::install_caps(crate::pet::Caps {
        playback: ModPlayback::new(|| PlaybackReading {
            playback_active: false,
            mouth_level: None,
        }),
        speech: ModSpeechRecognizer::disabled(),
        catalog,
        own_config: ModOwnConfig::disabled(),
        launcher: ModAppLauncher::new(|| Some("http://127.0.0.1:18080/app/".to_string())),
    });
    let (readiness, signal) = readiness_channel();
    signal.publish(18080);
    crate::pet::install_readiness(readiness);
}

/// 在 X 服务器上查我们的窗。返回匹配的行（空 = 没找到）。
fn find_our_window() -> Vec<String> {
    let Ok(out) = Command::new("xwininfo").args(["-root", "-tree"]).output() else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.contains("live2d-ai-desk-pet"))
        .map(str::to_string)
        .collect()
}

#[test]
#[ignore = "需要真 X 服务器；用 DESK_PET_X11_E2E=1 显式开启"]
fn x11_opens_a_real_window() {
    if std::env::var("DESK_PET_X11_E2E").as_deref() != Ok("1") {
        println!("跳过：未设 DESK_PET_X11_E2E=1");
        return;
    }
    // 需要真模型；本机没有就跳过（不伪造绿灯）。
    // 只认显式环境变量：本仓干净检出**不含**模型资产，也**不**回落到任何平台仓
    // 绝对路径（M4 独立依赖后桌宠仓不再指向平台仓）。要跑这条真机验收时自行指定：
    //   DESK_PET_X11_E2E=1 DESK_PET_MODEL_ROOT=<含 bai 的模型根> cargo test ...
    let Ok(model_root) = std::env::var("DESK_PET_MODEL_ROOT") else {
        println!("跳过：未设 DESK_PET_MODEL_ROOT（本仓不含模型资产）");
        return;
    };
    if !std::path::Path::new(&model_root)
        .join("bai/runtime/bai.model3.json")
        .is_file()
    {
        println!("跳过：{model_root} 下没有 bai 模型");
        return;
    }
    install_minimal_caps(&model_root);

    // 探针线程：等 2 秒后查窗，查到就退出整个测试进程（窗循环是死循环）。
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(2));
        let found = find_our_window();
        assert!(!found.is_empty(), "X 服务器上找不到 live2d-ai-desk-pet 窗");
        println!("找到窗：{}", found.join(" | "));
        std::process::exit(0);
    });

    // 真开窗（阻塞的帧循环）。
    let result = crate::pet::run_once_linux(DeskPetConfig::default());
    // 只有开窗失败才走到这里（成功时窗循环一直在跑，靠上面的 exit 结束进程）。
    panic!("开窗失败：{result:?}");
}
