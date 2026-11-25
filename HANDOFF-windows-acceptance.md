# desk-pet Windows 验收移交包

> 生成时间：2026-11-25　基线：Mod 仓 `9e1cce0`　宿主 `be7d8140`
>
> **你没参与本轮对话，这份文档是自足的。**读完你就能在 Windows 上独立验收。

---

## 0. 一句话背景

桌宠窗（Win32 分层窗 + OffscreenRenderer + 气泡 + 会话框 + 按住说话 ASR）
原本住在宿主 crate `live2d-ai-desktop/src/desk_pet/`，现已**整体搬进独立 Mod 仓库**
`live2d-ai-mod-desk-pet`（`src/pet/`）。

宿主侧已删除：`desk_pet/` 目录、`--desk-pet` 命令行、`POST /api/v1/desk-pet/mode` 专用路由。

**开窗的唯一正常入口 = 宿主启用 desk-pet 这个 Mod。**

⚠ **十二条 Windows 真机验收（H1–H12）一条都没跑过。** 本轮所有「绿」只覆盖：
编译通过、Linux 单测真跑、Linux 上真的开出窗（`xwininfo` 外部确认）。
「窗在 Windows 桌面上长什么样、透明对不对、穿透对不对」——全部未验。

---

## 1. 二进制从哪来（三种来源，按优先级）

### 来源 A：WSL2 交叉编译的**测试 exe**（已验证可出，11.6 MB）

```bash
cd /home/skystar/live2d-ai-mod-desk-pet
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo test --release --target x86_64-pc-windows-gnu --lib --no-run
# 产物：target/x86_64-pc-windows-gnu/release/deps/live2d_ai_mod_desk_pet-<hash>.exe
```

本次实际产出（可直接取用）：

```
文件：live2d_ai_mod_desk_pet-5280b4c0fe6ec2ec.exe
大小：11,620,284 字节
sha256：010a83d6c7fc9b8d9e922f275bc08d1e86570bb36e7e99efa9ebcc95364dfd2b
类型：PE32+ executable for MS Windows 5.02 (console), x86-64
```

**DLL 依赖全是系统 DLL，不需要带 mingw 运行时**（已 objdump 确认，
列表里没有 `libgcc_s_seh-1.dll` / `libwinpthread-1.dll`）：

```
KERNEL32 USER32 USERENV WS2_32 combase ole32 oleaut32 mmdevapi propsys rpcrt4
msvcrt ntdll bcryptprimitives + api-ms-win-core-* 若干
```

跑法：把 exe 拷到 Windows 上，双击或 `cmd` 里执行。它会跑 135 条单测，
末行形如 `test result: ok. 135 passed; 0 failed; 1 ignored`。

**这是「先确认 Windows 上单测也绿」的最快一步**——不用编宿主、不用配模型、
不用起服务。

### 来源 B：完整发布包

```bash
cd /home/skystar/Live2D-Ai-companion
python3 scripts/pack_windows_glue.py   # 需要 flutter + wasm 工具链
```

`PINNED["desk-pet"]` 已 bump 到 `e459e461b421f098dc7c487ccd99a05bb56f8f85`，
包内 `mods.json` 出厂是 `"desk-pet": { "enabled": false }`（**出厂停用，迁移没改这条**）。

### 来源 C：Windows 原生编译（前两条都不可行时）

```powershell
# 需要 VS Build Tools（含 lib.exe）+ rustup target add x86_64-pc-windows-msvc
cd live2d-ai-mod-desk-pet
cargo test --release --lib        # 跑单测
cargo build --release             # 编 Mod（rlib，不产出 exe）
```

宿主的 exe 要在 `/home/skystar/Live2D-Ai-companion` 里编：`cargo build --release`。

### ⚠ 已知走不通的路（别浪费时间）

| 命令 | 结果 | 原因 |
| --- | --- | --- |
| `cargo test --target x86_64-pc-windows-gnu --no-run`（**debug**） | 失败 | `ayagami-render` 的 `crate-type=["cdylib","rlib"]` 在 mingw 下报 `export ordinal too large: 93189` |
| 同上 + `--all-targets` | 失败 | 同上（examples 也触发） |
| `cargo build --target x86_64-pc-windows-msvc` | 失败 | 缺 `lib.exe`（Visual Studio Build Tools） |
| `cargo check --target x86_64-pc-windows-msvc` | **成功** | 只 check 不链接 |

**关键**：`--release` 能过是因为优化后导出符号数下降。debug 过不去的坑别硬填。

---

## 2. 怎么启用 desk-pet

### 前提

`live2d-ai.toml` 的 `[llm]` / `[tts]` 至少要能起 supervisor。没有配置时宿主是
「纯控制平面」，窗里的「回到网页」与 ASR 都会静默不可用。

### 路径 1（推荐）：启动器页

1. 双击 `live2d-ai-desktop.exe`
2. 浏览器打开 `http://127.0.0.1:18080/`（会自动开）
3. 启动器页里找到 `桌面透传桌宠`，点「进入」/勾选启用

底层是 `POST /api/v1/mods/desk-pet`，body `{"action":"enable"}`。

### 路径 2：命令行（等价）

```cmd
curl.exe -X POST "http://127.0.0.1:18080/api/v1/mods/desk-pet" -H "Content-Type: application/json" -d "{\"action\":\"enable\"}"
```

### 路径 3：OBS 场景

双击包里的 `start-desk-pet-obs.cmd`。它会：起宿主 → 轮询 `/api/v1/app/status`
（最多 30 秒）→ 发 enable 请求 → 提示成功。

**不要**手工改 `mods.json` 来启用——那绕开宿主唯一写者（`ModRegistry::persist_manifest`），
与其并发的读改写会互相回滚、丢未知键。

### 正确的最小 `mods.json`（如果确实需要手改）

```json
{"mods":{"desk-pet":{"enabled":true,"config":{"hit":"opaque","opacity":1.0,"always_on_top":true,"height_ratio":0.75}}}}
```

`mods.json` 位置解析链：配置目录 → exe 旁兜底。

---

## 3. 验收前必读：窗失败 ≠ 崩溃

宠物窗是**旁路**。无桌面 / 无 GPU / 皮套包缺失 / Win32 调用失败，一律只
`tracing::error!(target: "desk_pet", …)`，**HTTP 服务继续、进程退出码不变**。

所以你会遇到「桌面没窗，但服务活得好好的」——这是设计，不是 bug。

---

## 4. 十二条验收（H1–H12）

每条固定四段：**操作 / 判据 / 失败先看哪 / 已知坑**。

### 日志从哪看

两个 tracing target：
- `target: "desk_pet"` —— 窗侧全部日志
- `target: "mod"` —— Mod 启停与能力注入

日志文件位置（按优先级）：`%XDG_DATA_HOME%` → `%HOME%/.local/share` →
`<exe目录>/logs` → `%LOCALAPPDATA%\live2d-ai\logs`，文件名 `live2d-ai.log.YYYY-MM-DD`。

---

### H1 基线：窗出现、位置、留边、只显示皮套

**操作**：启用 desk-pet，看桌面右下角。

**判据**：
- 窗出现在右下角，背景透明（能看到壁纸）
- 1920×1080 屏：窗 540×810，位置 `(1353, 243)`
- 计算式：高 = 屏高×0.75，宽 = 高×2/3，留边 `max(24, 屏高/40)`
- 日志有 `宠物窗布局` 与 `宠物窗已创建`

**失败先看**：`state_json.window.opened` / `reason`（见 H9），再看 `target: "desk_pet"` 有无 error。

**已知坑**：`height_ratio` 配置会改窗高，先确认 `config` 里是 0.75。

---

### H2 首帧透明

**操作**：启用后立刻看日志。

**判据**：日志 `首帧读回（直通 alpha）` 的 `coverage` **远小于 1**。
参考值：Windows 真机历史记录 **0.0825**；Linux 实测 **0.0823**。

**失败先看**：若 `coverage >= 0.999` 会额外打一条 warn
「首帧几乎整帧不透明：分层窗会显示一整块矩形」——有这条 warn 说明离屏清屏没透明，
与 OBS 无关，是渲染问题。

---

### H3 命中（`hit=opaque` 缺省）

**操作**：点角色身体 → 应能拖动；点皮套以外的空白区 → 应穿透到桌面（桌面图标可点）。

**判据**：点空白处，桌面图标被选中（不是窗被拖动）。

**失败先看**：`hit` 配置值；`target: "desk_pet"` 的 `开始拖动宠物窗` 是否误触发。

**已知坑**：alpha 阈值是 16（`hit.rs: ALPHA_HIT_THRESHOLD`），描边处 1~2 级的
抗锯齿残值不算命中——这是刻意的。

---

### H3b 拖动

**操作**：按住角色拖动 → 松手。

**判据**：窗跟手移动；松手位置即新位置；日志有 `宠物窗拖动结束（松手位置即新位置）`。

**失败先看**：`WM_CAPTURECHANGED` 兜底（切换输入法会让捕获被抢，应自动当松手）。
若窗卡在拖动态，说明兜底没生效。

---

### H3c `hit=window`（调试档）

**操作**：配置 `"hit": "window"` 后重开窗。

**判据**：**整矩形**吃鼠标，包括全透明像素。

**已知坑**：⚠ 验收完**必须改回 `opaque`**，否则用户点不到桌面。
实现靠 `raise_alpha_floor_for_window_mode` 把 alpha 抬到 1（肉眼不可见）。

---

### H3d `hit=through`

**操作**：配置 `"hit": "through"`。

**判据**：整窗穿透，点角色也不吃鼠标。

---

### H4 DPI

**操作**：在 150% 缩放的显示器上启用；跨显示器拖动。

**判据**：
- 窗不被系统放大糊掉
- 日志含 `process=per-monitor-v2`
- 跨屏拖动后 DPI 跟随（每帧读 `GetDpiForWindow`）

---

### H5 穿透不影响主链 ⭐ 高价值

**操作**：窗开着时，完整跑一轮聊天（LLM → TTS → 口型）。

**判据**：
- `GET /` 启动器 200，`GET /app/` 200
- 一轮对话文字正常上屏、有声音、口型动
- 关窗（`WM_CLOSE`）后服务不退、退出码不变

**这条只有真机能验**：需要「窗开着」与「服务活着」同时成立。

---

### H6 失败旁路

**操作**：临时把 `assets/models/bai` 改名。

**判据**：
- 窗不开
- 只记 `tracing::error!(target: "desk_pet")`
- **HTTP 服务继续**，进程退出码不变
- `state_json.window.reason` 如实说明

**验收后记得改回来。**

---

### H7 无 GPU / 无桌面

**操作**：远程桌面，或禁用显卡。

**判据**：`OffscreenRenderer::new` 失败 → 窗不开但**不崩**；服务继续。

---

### H8 网页 ↔ 桌宠切换

**操作**：
```cmd
curl.exe -X POST "http://127.0.0.1:18080/api/v1/mods/desk-pet" -H "Content-Type: application/json" -d "{\"action\":\"command\",\"command\":\"mode\",\"args\":{\"mode\":\"web\"}}"
```

**判据**：窗关闭 + 系统浏览器打开 `/app/`。再传 `"mode":"pet"` 开回来（**幂等，不叠第二扇**）。

**已知坑**：⚠ 快速「停用 → 启用」有概率开不回窗。本轮已修
（`close_pet` 现在有界等待线程收尾），但**需要在真机复验**。

---

### H9 可观测 ⭐ 最容易验

**操作**：
```cmd
curl.exe http://127.0.0.1:18080/api/v1/mods/desk-pet/state
```

**判据**：
- `window.opened`：窗开时 `true`、关时 `false`
- `window.reason`：`"mod_window"` 或 `"not_open"`
- **绝不能出现 `"host_window"`**（那是迁移前的旧值，已删）

**这条在 Linux 上也是完整覆盖的**，真机应得到同样结果。

---

### H10 OBS 绿幕

**操作**：
```cmd
set LIVE2D_AI_DESK_PET_CHROMA=green
start-desk-pet-obs.cmd
```

**判据**：OBS Window Capture + Chroma Key `#00FF00` 干净。
非法值（如 `blue`）→ 回落 `transparent` 并告警。

**已知坑**：变量名 `LIVE2D_AI_DESK_PET_CHROMA` **不能改**，cmd 脚本依赖它。

---

### H11 按住说话

**操作**：配好 `[asr].api_key_env` 后，按住角色 ≥300ms 说话 → 松手。

**判据**：气泡出现识别文本。

**没配钥匙时**：给出「没配识别钥匙」提示，**不打上游**
（`ModSpeechRecognizer` 返回 `Unconfigured`）。

**这条只有真机能验**（需要麦克风）。

---

### H12 换肤

**操作**：右键菜单选另一套皮套。

**判据**：
- 只改 `mods.desk-pet.config.skin`
- 换失败保留旧皮套（不关窗、不崩）

---

## 5. 证据表（填这个）

| # | 项 | 结果 | 证据（日志片段 / 截图 / 命令输出） |
| --- | --- | --- | --- |
| 单测 | Windows 上跑测试 exe | ☐ | `test result: ...` |
| H1 | 基线 | ☐ | |
| H2 | 首帧透明 | ☐ | coverage=? |
| H3 | 命中 | ☐ | |
| H3b | 拖动 | ☐ | |
| H3c | hit=window | ☐ | |
| H3d | hit=through | ☐ | |
| H4 | DPI | ☐ | |
| H5 | 主链不受影响 | ☐ | |
| H6 | 失败旁路 | ☐ | |
| H7 | 无 GPU | ☐ | |
| H8 | 网页↔桌宠 | ☐ | |
| H9 | 可观测 | ☐ | state_json 输出 |
| H10 | OBS 绿幕 | ☐ | |
| H11 | 按住说话 | ☐ | |
| H12 | 换肤 | ☐ | |

### 一条硬规矩

**没跑就写没跑，不许把 Linux 单测绿写成 H 项绿。**

本轮已经有过一次这样的教训：设计文档里 H2 的 Windows 真机值 0.0825
被误当成「Linux 也验过了」，实际上是两个不同的数字（0.0823）。

---

## 6. 参考数字（对比用）

| 项 | 值 | 来源 |
| --- | --- | --- |
| Linux 单测 | 135 passed / 1 ignored | 本轮实测 |
| Windows gnu check | 退出码 0、零警告 | 本轮实测 |
| 首帧 coverage（Linux） | 0.0823 | 本轮实测 |
| 首帧 coverage（Windows 真机） | 0.0825 | 历史记录（`window.rs` 头注） |
| 1920×1080 窗矩形 | `(1353, 243, 540, 810)` | 单测断言 |
| 2560×1600 窗矩形 | 800×1200 | Linux 实测（`xwininfo`） |
| Mod 仓依赖包数 | 327（迁移前 14） | `Cargo.lock` |
