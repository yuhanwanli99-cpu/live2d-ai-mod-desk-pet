//! `desk-pet` 协议 2 进程包入口（S6 / M4）：真正的独立进程桌宠。
//!
//! 协议 1（schema 2 基础进程包）的旧入口只建一扇占位 Win32 窗、打 `READY`；
//! 本文件在 S6 换成协议 2 的完整运行时：读宿主注入的启动上下文 → 握手 →
//! 装能力 → 开真桌宠窗 → 上报就绪 → 等关窗 / 停用。真实逻辑全在
//! [`live2d_ai_mod_desk_pet::standalone`]，本文件只负责「打版本行 + 映射退出码」。
//!
//! 失败输出契约（DESIGN §4）：stderr 给人话，stdout 单独一行
//! `FAIL <code>: <message>`，退出码 2（上下文/协议）/ 3（窗口/模型）/ 4（宿主不可达）。
//!
//! 非 Windows 仍保留可编译空壳：`cargo test` 与交叉检查不受影响；真窗只有
//! Windows 发行物需要（Linux X11 窗走的是宿主进程内的 Mod 路径）。

#[cfg(not(windows))]
fn main() {
    // 仅 Windows 发行；非 Windows 保留一个可编译的空壳，避免 `cargo test` 破。
    println!("desk-pet process-mod stub (non-windows build)");
}

#[cfg(windows)]
fn main() {
    // 出包版本（`DESK_PET_PKG_VERSION` 在编译期注入；A=1.0.0 / B=2.0.0）。
    const PKG_VERSION: &str = match option_env!("DESK_PET_PKG_VERSION") {
        Some(version) => version,
        None => "dev",
    };
    // 保留协议 1 习惯的版本行（宿主按行扫 READY，多一行不影响判据）。
    println!("PKG_VERSION={PKG_VERSION}");

    match live2d_ai_mod_desk_pet::standalone::run_standalone() {
        Ok(()) => {}
        Err(error) => {
            eprintln!(
                "desk-pet: {}（code={}，exit={}）",
                error.message(),
                error.code(),
                error.exit_code()
            );
            // 宿主判据：stdout 单独一行 `FAIL <code>: <message>`。
            println!("FAIL {}: {}", error.code(), error.message());
            // process::exit 不跑析构、也不保证缓冲被刷；这两行是宿主分类的依据，
            // 显式 flush 一次，别让「管道缓冲」把失败行吞掉。
            {
                use std::io::Write as _;
                let _ = std::io::stdout().flush();
                let _ = std::io::stderr().flush();
            }
            std::process::exit(error.exit_code());
        }
    }
}
