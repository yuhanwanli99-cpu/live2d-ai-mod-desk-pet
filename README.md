# live2d-ai-mod-desk-pet

桌面透传桌宠的**配置与可观测面** Mod。crate 名 `live2d-ai-mod-desk-pet`，
稳定 id **`desk-pet`**，工厂 **`FACTORY`**（`DeskPetFactory`），`api_version = 1`。

> **现行状态（2026-11-29，S6 / 0.8.0-rc.4）**：本仓已交付**完整独立进程桌宠**——
> desk-pet.exe 是 schema 2 / protocol 2 进程包，自读宿主注入的启动上下文，经本机
> 能力协议 2 取播放/语音/模型目录/自有配置/打开会话能力，然后复用本仓原有窗子系统
> 开真实 Live2D 桌宠窗。下文「拆分进行中 / 窗仍在宿主 / 本 crate 不链 Win32」等句子
> 是 D1 迁移前的历史记录，以 docs/s6-standalone-runtime.md 为准。出包：
> DESK_PET_PKG_VERSION=2.0.0 cargo build --release --target x86_64-pc-windows-gnu --bin desk-pet。

本仓库是**独立本地仓库**（仓库根 = crate 根，`Cargo.toml` 末尾空的 `[workspace]`），
不是平台仓 submodule。平台仓缺省提交**不引用**它（工厂表仍是空表，
`mod_count_is_zero` 不变）。**除 `vendor/` 下三个契约 crate 的冻结副本外**，
本仓不含平台仓代码、也不引用平台仓路径——机器上没有平台仓 checkout 也能
`cargo test` / 交叉出包（见下节「依赖与独立构建」与 `docs/DEPENDENCIES.md`）。

## 依赖与独立构建（vendor，2026-11-30 起）

三条跨仓依赖（`live2d-ai-mod-system` / `live2d-ai-mod-protocol` / `l2d`）在
M4/F1 收口轮从**`file` 本地仓库 git pin** 改为本仓 `vendor/` 下的**冻结副本**
（`Cargo.toml` 用 `path`）：

| crate | vendor 版本 | 内容来源 rev（平台仓） | 许可 |
| --- | --- | --- | --- |
| `live2d-ai-mod-system` | `0.7.0-rc.1` | `3a92b002e5b469e2cc11147faa6fab14c65cc07e`（D4 收口） | AGPL-3.0-only |
| `live2d-ai-mod-protocol` | `0.8.0-rc.3` | `8dee44b6347ff802d356cd412d79f0d5a589ea06`（feat(protocol)） | AGPL-3.0-only |
| `l2d` | `0.7.0-rc.1` | `3a92b002e5b469e2cc11147faa6fab14c65cc07e`（D4 收口） | MIT OR Apache-2.0 |

- **来源**：平台仓 `Live2D-Ai-companion`（本轮盘点 HEAD
  `68a14cae938317711351fcb4134f407deccd99eb`）。副本内容与上表 rev **逐文件
  字节一致**（vendoring 时 `git hash-object` 对 `git ls-tree -r <rev>` 逐文件校验：
  上游 51 个文件中 **48 个**字节一致；另 3 个 `Cargo.toml` 只把 workspace 继承字段
  （version / edition / rust-version / authors / lints）显式展开，版本号取该
  rev 的平台 `workspace.package.version`。
- **为什么 vendor**：让桌宠仓**干净检出即可构建**——不再依赖平台仓工作树
  分支 / rev 是否存在、不再需要`file` 本地仓库源可解析；换机 / fork / CI 不会
  因为平台仓路径缺失而构建失败。协议 2 形状也随之冻结在副本里（改它 =
  改协议，须走协议评审）。
- **怎么更新**：见 `vendor/README.md`（`git archive` 取件 + 显式化字段 +
  重生成 `Cargo.lock` + 重跑干净检出证据）。升级是**显式动作**，不自动
  跟随平台仓 HEAD；历史 pin 与完整流程见 `docs/DEPENDENCIES.md`。
- **门禁基线**：干净检出 `cargo test` = **160 passed**（另有既有
  `#[ignore]` 不计入），与 vendor 前一致；`cargo test --locked` 可用。
- **许可**：`vendor/l2d` 是 `MIT OR Apache-2.0`（上游兼容第三方部分，
  不按 AGPL 重新授权），两个契约 crate 是 `AGPL-3.0-only`；各目录带
  LICENSE 全文副本，详见 `docs/DEPENDENCIES.md`。

## 这是什么 / 不是什么

**是**：

- 一份**静态设置 schema**（四个键：`hit` / `opacity` / `always_on_top` / `height_ratio`），
  前端按现有 Mod 卡片渲染，不另起第二套设置页；
- 一份与宿主**同一张表**的配置解析回落（坏配置只回落该字段，永不 `Err`）；
- 一份只读状态快照 `state_json`（形状见下），订阅 `VoiceStarted` / `VoiceEnded`
  维护一个 `voice_active` 布尔。

**不是**：

- **窗口代码尚未搬完**（迁移中，见下节「迁移进度」）。透传窗（Win32 +
  `OffscreenRenderer` + 帧循环）**当前仍在**主仓
  `crates/live2d-ai-desktop/src/desk_pet/`；本仓已具备搬入它所需的依赖与
  `unsafe` 策略（S1），纯函数层正在搬入（S2）。搬完后宿主侧那条
  `--desk-pet` 命令行分支随之删除；
- **依赖 `l2d` 与 `cpal`（S1 起）**：`l2d` 提供 `OffscreenRenderer` /
  `RgbaFrame` / `ModelPackage`（经 `ayagami-render` 拉进 `wgpu` 29），
  `cpal` 提供按住说话的**麦克风输入**流。依赖方向仍是「Mod → 主仓 crate」，
  **不**依赖 `live2d-ai-desktop`（不反向依赖宿主二进制）。
  **仍不依赖 `live2d-ai-runtime`**：现宿主代码里 `talk_win.rs` 直接调
  `live2d_ai_runtime::asr::deepseek`，但 S4 会把 ASR 换成宿主能力
  `ModSpeechRecognizer`（密钥 / URL / 超时全留宿主），届时那条边由能力句柄
  替代——本仓**不**读密钥、不读 `.env`、不发网络请求这一条不变；
- **不是表演核心**：不调用 LLM、不写 `[llm]` / `[tts]`、不接
  `ModServices.action_tx`（仍休眠）、不画皮套、不做口型。口型仍在 wasm 的音频时钟里，
  `voice_active` 只是给设置页看的布尔，**不驱动嘴**；
- **不做拖拽 / 命中 / DPI**：那三件在宿主窗创建路径（见配对计划 H3 / H4）；
- **不复用已删除的旧桌宠 Mod id**（宿主文件夹扫描的拒绝表已守着那一行，本仓刻意
  不把旧 id 字面写进来），也不从 `checkpoint/pre-d1-dormant` 拷回旧 crate。

## 配置合同

JSON 住在 `mods.json` 的 `mods.desk-pet.config`，**不回流** `live2d-ai.toml`。
与宿主 `crates/live2d-ai-desktop/src/desk_pet/config.rs` 的 `PetConfig` **同一张表**
（改键名或边界必须两边同改；本仓刻意不 path 依赖宿主）。

| key | kind | 缺省 | 边界 |
| --- | --- | --- | --- |
| `hit` | select | `opaque` | `through` 整窗穿透；`opaque` 按 alpha 命中；`window` 整矩形吃鼠标 |
| `opacity` | number | `1.0` | `min = 0.1`，`max = 1.0`（**永不为 0**） |
| `always_on_top` | bool | `true` | |
| `height_ratio` | number | `0.75` | `min = 0.25`，`max = 0.9` |

坏配置不是错误：未知字符串 / 缺键 / 非数字 / 非有限值 ⇒ **该字段**回落缺省；
有限但越界的数字 ⇒ 钳到边界；其余字段照常。`Number` 字段的 schema 没有 default 槽，
缺键时的数字由解析函数回落，不靠前端先写进文件。

## `state_json`（键集合锁死）

```json
{
  "hit": "opaque",
  "opacity": 1.0,
  "always_on_top": true,
  "height_ratio": 0.75,
  "voice_active": false,
  "window": { "opened": false, "reason": "host_window" }
}
```

- 前四项来自本 Mod 的 config（同一套回落）；
- `voice_active` 由 `VoiceStarted` / `VoiceEnded` 翻转，`shutdown` 复位；
- `window.opened` **本版恒 `false`**、`window.reason` 恒 `host_window`：Mod 不持有 HWND，
  也不去桌面进程里查窗（`state_json` 跑在 web_api 线程上，查窗会阻塞 HTTP）。
  窗开没开看宿主日志 `target: "desk_pet"`。

没有 secret 字段；`state_json` 不写盘、不走网络。

## 迁移进度（S0–S7，2026-11-25 起）

按 `docs/audit/2026-11-24-desk-pet-mod-boundary/DESIGN-desk-pet-migration.md` §7 执行。
每步独立验收，写在这里的是**已做到的事实**，未做的明确写未做。

| 步 | 内容 | 状态 |
| --- | --- | --- |
| S0 | 冻结基线（行数 / 测试数 / HEAD） | ✅ companion `3a92b002`：`desk_pet/` 26 文件 / 6,932 行 / 91 条 `#[test]` |
| S1 | 本仓加 `l2d` + `cpal` 依赖；收窄 `unsafe` 策略 | ✅ `Cargo.lock` 14 → **327** package；`cargo check --offline` = 0；**Windows 交叉编译 `--target x86_64-pc-windows-gnu` = 0**（这解掉了设计文档 U1 那条未核实项） |
| S2 | 搬纯函数层 | ⏳ 进行中 |
| S3 | 搬 Win32 绑定层 | 待做 |
| S4 | 换驱动（`FrontendEvents` / `ModModelCatalog` / `ModPlayback` / `ModSpeechRecognizer` / `ModOwnConfig`） | 待做 |
| S5 | 生命周期接进 `ModRuntime` | 待做 |
| S6 | 宿主侧拆除（删 `desk_pet/`、`--desk-pet`） | 待做 |
| S7 | 打包链路 bump | 待做 |

**系统依赖（S1 新增）**：Linux 上 `cpal` 走 ALSA，需 `libasound2-dev`；`l2d` 经
`ayagami-render` 需要 `pkg-config`。首次构建会拉 `wgpu` / `winit` /
`ayagami-render` 一整条链，墙钟明显长于原来的 14 package。

## 挂回主仓（维护者手动，**没有动态加载器**）

按主仓 `docs/architecture/two-repo-mods.md` §4 的五步挂载：

1. 主仓根 `Cargo.toml` 的 `[workspace.dependencies]` 加
   `live2d-ai-mod-desk-pet = { path = "../live2d-ai-mod-desk-pet" }`；
2. `crates/live2d-ai-desktop/Cargo.toml` 加 `live2d-ai-mod-desk-pet = { workspace = true }`；
3. `crates/live2d-ai-desktop/src/main.rs` 的 `AVAILABLE_MOD_FACTORIES` 注册
   `&live2d_ai_mod_desk_pet::FACTORY`，并把工厂数断言改成当时那条分支的数量；
4. 本 Mod 没有独立宿主路由（不像 external/chat、voice/transcript），宿主集成只有
   开窗条件 + 注册表里的 enable；
5. 要缺省启用才动 `cli_entry::default_mods_manifest`——**缺省提交不做这一步**。

缺省分支**不要**带上挂载改动；演练放在单独分支（见计划 rc.3）。

## 开窗条件（宿主行为，本仓只提供配置与状态）

窗打开的条件是下面两条之一：命令行 `--desk-pet`，或本进程工厂里有 `desk-pet` 且
`mods.json` 里 `enabled` 为真。两条都不满足就不开窗（双击与 `--web` 保持今天的样子）。
命令行优先于 `enabled: false`；工厂为 0 时只有命令行能开窗。
非 Windows 的 `--desk-pet` 仍是**退出码 2** 的用法错误（不 bind、不开窗）。

## 门禁

```bash
cd <桌宠仓>
cargo test
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
```

不并进主仓的 `rust-ratio`。宿主侧（主仓）门禁另见配对计划 §6。

## 许可

本仓代码 AGPL-3.0-only（见 `LICENSE`），与平台仓及模板 crate 一致。

`vendor/` 下三个冻结副本各有自己的许可：
- `live2d-ai-mod-system` / `live2d-ai-mod-protocol`：**AGPL-3.0-only**
  （随目录带平台仓 `LICENSE` 全文副本）；
- `l2d`：**MIT OR Apache-2.0**（上游兼容第三方部分，随目录带
  `LICENSE-MIT` / `LICENSE-APACHE`，**不**按 AGPL 重新授权）。

公开仓库：未推送（按计划，维护者另说再推）。
