# S6 · 独立进程桌宠（协议 2 运行时，2026-11-29）

> 本文描述**现行**：本仓的 `desk-pet.exe` 不再是「最小 Win32 窗替身」，而是完整
> 桌宠运行时；窗/气泡/命中穿透/右键菜单/换肤/OBS/按住说话都还是本仓原有实现，
> 宿主能力改由**进程间能力协议 2** 提供。旧文档里「窗仍在宿主 desk_pet/」「本 crate
> 不链 Win32/wgpu」等说法属于 D1 迁移前的历史，不要再据此判断现状。

## 一、进程模型

```
宿主 live2d-ai-desktop（平台仓）
  ├─ spawn mods/desk-pet/desk-pet.exe 并注入 6 个 LIVE2D_MOD_* 环境变量
  ├─ HTTP :18080 /api/v1/mod-runtime/{hello,ready,error,close,call}
  ├─ WS   :18080 /api/v1/mod-runtime/events（snapshot/event/playback/heartbeat/resync/shutdown）
  └─ GET /api/v1/mods/runtime（handshake/function_ready/window/last_error/log_tail）

桌宠进程 desk-pet.exe
  ├─ src/standalone.rs     读上下文 → hello → 装能力 → 开窗 → ready → 收尾
  ├─ src/protocol_client/  手写最小 HTTP/1.1 + tungstenite WS 客户端 + 续接/去重/重连
  └─ src/pet/              原有窗子系统（window/companion/bridge/bubble/menu/skin/talk/capture）
```

## 二、能力接缝映射（`src/protocol_client/caps.rs` + `src/standalone.rs`）

| mod-system 能力 | 来源 |
| --- | --- |
| `ModPlayback` | WS `playback` 帧最新值（30Hz） |
| `ModSpeechRecognizer` | `speech.recognize`（整段 WAV base64；稳定错误码映射回 `SpeechError`） |
| `ModModelCatalog` | Welcome.model（换肤与出厂模型检查） |
| `ModOwnConfig` | `config.patch` / `config.get`（窗口菜单的置顶/皮肤写回） |
| `ModAppLauncher` | `app.open_session`（回到 web → 宿主拉起原生会话） |
| `HostReadiness` | `readiness_channel()`，握手成功即发布宿主端口 |
| say 出口 | `session.say`（按住说话识别后的文本进主链） |
| 前端事件 | WS `event` → 本地 `FrontendEventHub` → 原有 `bridge` 气泡/口型路径 |

## 三、生命周期与失败语义

- stdout 第一行 `READY`（宿主启动门）；随后 hello 成功才算协议就绪；窗口真正上屏
  后 `POST ready`（`function_ready`）。
- 退出码：2 = 启动上下文缺失 / 协议≠2；3 = 窗口或模型不可用；4 = 宿主不可达
  （连续 30s 或 401）。stderr 带 `FAIL <code>: <message>`。
- 断线：WS 断开 → 200ms→2s 退避重连，带 `after=last_seq`；重连快照只采纳状态、
  不推进去重游标（让宿主补发的 `seq>after` 事件生效）；`resync` 快照权威采纳；
  `seq<=last_seq` 一律丢弃并记 `duplicate_event_ignored`。
- 停用/卸载：收到 `shutdown` 帧 → 关窗 → `POST close` → 退出 0；进程崩溃由宿主
  回收并在运行时状态里变 `exited`。
- 单实例：宿主运行表保证同一 id 一个进程；进程内窗线程单例沿用 `pet::runtime`。

## 四、出包（桌宠仓独立）

```bash
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
DESK_PET_PKG_VERSION=2.0.0 \
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo build --release --target x86_64-pc-windows-gnu --bin desk-pet
```

产物是 `PE32+ x86-64`；发布包 = `mod.toml`（`schema = 2`、`id = "desk-pet"`、
`protocol = "2"`、`entry = "desk-pet.exe"`）+ `desk-pet.exe`。不依赖宿主源码目录，
只依赖本仓 `vendor/` 下 `live2d-ai-mod-protocol` / `live2d-ai-mod-system`
的冻结副本（`path` 依赖，见 `DEPENDENCIES.md`），不需要平台仓 checkout。

## 五、复验

M4 自验证据在 `D:/live2dai/artifacts/s6-desk-pet/`：最终 ZIP 上生命周期 23/23、
特性 8/8、断线 9/9、协议探针 10/10，合计 50/50（`logs/final-summary.json`）。
复跑入口：`scripts/s6-verify-final.ps1`、`scripts/s6-regress.ps1`（rc.3 的
M2/M3/M5 回归）、`scripts/s6-pack.ps1`（发布候选包）。
