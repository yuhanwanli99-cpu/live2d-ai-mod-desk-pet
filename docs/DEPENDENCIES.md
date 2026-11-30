# 依赖与独立构建（vendor 三契约 crate）

> 本文件是桌宠仓的 **SOURCES / 依赖说明**（2026-11-30，M4/F1 收口 P3）。
> 一句话：三条跨仓依赖从 **平台仓 `file` 本地仓库 git pin** 改成**本仓 `vendor/` 冻结
> 副本**，桌宠仓从此**干净检出即可构建**；代码行为、协议 2 字段、包版本
> （`DESK_PET_PKG_VERSION=2.0.0`）都不变。

## 1. 形态（before → after）

| crate | before（2026-11-30 前） | after | vendor 版本 | 内容来源 rev（平台仓） |
| --- | --- | --- | --- | --- |
| `live2d-ai-mod-system` | `git = …`（`file` 本地仓库）, rev `3a92b002…` | `path = "vendor/live2d-ai-mod-system"` | `0.7.0-rc.1` | `3a92b002e5b469e2cc11147faa6fab14c65cc07e` |
| `live2d-ai-mod-protocol` | `git = …`（`file` 本地仓库）, rev `8dee44b6…` | `path = "vendor/live2d-ai-mod-protocol"` | `0.8.0-rc.3` | `8dee44b6347ff802d356cd412d79f0d5a589ea06` |
| `l2d` | `git = …`（`file` 本地仓库）, rev `3a92b002…` | `path = "vendor/l2d"` | `0.7.0-rc.1` | `3a92b002e5b469e2cc11147faa6fab14c65cc07e` |

- 版本号取**取件 rev 的平台 `[workspace.package].version`**（不是随手编的；
  `live2d-ai-mod-system` / `l2d` 在 D4 收口后平台未再改，故仍是 `0.7.0-rc.1`；
  `live2d-ai-mod-protocol` 是协议 2 契约提交所在版本 `0.8.0-rc.3`）。
- `Cargo.lock` 里这三条 `source = "git+…"`（`file` 本地仓库源）已消失，只剩 `name/version/
  dependencies`（path 包无 source），锁文件其余 350 个 package 未变。
- 其它依赖**没动**：`serde_json` / `tungstenite` / `tracing-subscriber` /
  `cpal` / `tracing`；`l2d` 的外部依赖也保持原样（见 §4）。

## 2. 为什么 vendor

1. **干净检出即可构建**：机器上不需要平台仓 checkout，也不需要 `file` 本地仓库
   源可解析。`cargo test` / Windows 交叉出包在换机、fork、CI 上都成立。
2. **不受平台仓漂移影响**：原 `file` 本地仓库 git pin 依赖平台仓里该 rev 仍可达；
   平台仓被 GC / 改名 / 换路径，本仓构建直接失败（且失败信息与桌宠代码无关）。
3. **协议 2 形状可评审地冻结**：`live2d-ai-mod-protocol` 的字段 / 类型 /
   错误码就是协议本身。冻结副本进版本库后，改动必须显式（见 §5），
   不会因为平台仓推进而被静默带走。
4. **代价**：升级变成显式动作，要同步版本号、锁文件、证据（见 §5）。

## 3. 来源与许可

- **来源仓库**：平台仓 `Live2D-Ai-companion`（桌宠仓的姊妹本地仓）。
  本轮 vendoring 时盘点 HEAD = `68a14cae938317711351fcb4134f407deccd99eb`
  （2026-11-29，`docs(0.8): M4 复验证据补充 rc.3 回归`）。
- **内容**：每个文件与 §1 表中 rev 的 `crates/<crate>/` **逐字节一致**
  （vendoring 时对每个文件跑 `git hash-object` 并与
  `git ls-tree -r <rev> crates/<crate>` 的 blob SHA 比对：上游 51 个文件中
  **48 个一致**；另 3 个 `Cargo.toml` 仅显式化 workspace 字段（见下条）。
- **本仓内唯一改动**：`vendor/*/Cargo.toml` 把平台仓 workspace 继承字段
  （version / edition / rust-version / authors / license / lints）显式展开；
  新增 `VENDOR.md`（每个 crate 的来源说明）与两个 AGPL crate 的 `LICENSE`
  全文副本（平台仓根 `LICENSE` 的拷贝，34805 字节）。
- **许可**：
  | crate | 许可 | 随副本文件 |
  | --- | --- | --- |
  | `live2d-ai-mod-system` | `AGPL-3.0-only` | `vendor/live2d-ai-mod-system/LICENSE` |
  | `live2d-ai-mod-protocol` | `AGPL-3.0-only` | `vendor/live2d-ai-mod-protocol/LICENSE` |
  | `l2d` | `MIT OR Apache-2.0` | `vendor/l2d/LICENSE-MIT` + `LICENSE-APACHE` |
  平台仓的许可边界（`LICENSE-SCOPE`：项目代码 AGPL-3.0-only，`l2d` 为上游
  兼容第三方部分、不按 AGPL 重新授权）在副本里保持原样，不改写。
- **只 vendor 这三只**：`live2d-ai-core` / `live2d-ai-desktop` /
  `live2d-ai-runtime` / `l2d-preset` / `l2d-wasm-demo` / 其它 Mod crate
  **都没有**拷进来。

## 4. 外部依赖不变（不在 vendor 内）

- `l2d` → `ayagami` / `ayagami-render`：上游 git pin
  `640ae4b10bad8def1adcacdada4f8241b484c169`（`github.com/AyagamiDev/ayagami`），
  `wgpu = "29"`、`glam = "0.33"`、`pollster = "0.3"`、
  `image = "0.25"`（`default-features = false` + `png`）。一个没改。
- `live2d-ai-mod-system` → `serde_json = "1"`、`log = "0.4"`。
- `live2d-ai-mod-protocol` → `serde = "1"`（`derive`）、`serde_json = "1"`。
- 因此 `Cargo.lock` 的依赖图与 vendor 前一致（仍会从 crates.io / 上游 git
  拉 `wgpu` 等；本机第一次构建需要网络或已有 cargo cache——这与 vendor 前
  完全一样，**不是**本仓新引入的要求）。

## 5. 如何升级（显式动作）

完整命令见 `vendor/README.md`「如何升级」。纪律摘要：

1. 平台仓目标 rev 必须**已提交**并拿到 full SHA；不接受工作树。
2. `git archive <rev> crates/<crate> | tar -x -C vendor --strip-components=1`
   重取单 crate；同步显式化 `Cargo.toml` 的 workspace 字段。
3. 同步更新 `VENDOR.md`、`vendor/README.md`、本文件、`README.md` 的 rev /
   版本 / 日期。
4. 重生成 `Cargo.lock`（只允许动这三个 package 的 source/version 条目）。
5. 重生成 `vendor/SHA256SUMS` 并 `bash vendor/verify.sh` 校验。
6. 干净检出（无平台仓、空 target）跑 `cargo test` + Windows 交叉构建，证据
   落 `artifacts/final-close-20261130/desk-pet-deps/`。
7. 本地提交，提交信息写「旧 rev → 新 rev + 为什么升 + 验证结果」。

**禁止**：在 vendor 里手改协议字段 / 类型 / 错误码；为了本地编译改 vendor
依赖版本；把平台仓其它 crate 一并拷进来；自动跟随平台仓 HEAD。

## 6. 干净检出验证（本轮实测）

证据目录：`D:/live2dai/artifacts/final-close-20261130/desk-pet-deps/`
（日志 / 产物 SHA / cargo metadata / grep 结果 / 校验清单）。

验证口径与结果：

1. **干净克隆**：`git clone <本仓> <新目录>`，不带 `target/`，机器上**不需要**
   平台仓 checkout；仓库内 `grep` 无`file` 本地仓库依赖源、
   无指向平台仓 / 旧树的绝对路径。
2. **`cargo test`**（空 target，Linux）：**160 passed / 0 failed**（另有既有
   `#[ignore]` 不计入），与 vendor 前基线一致。
3. **Windows 交叉构建**：
   `DESK_PET_PKG_VERSION=2.0.0 CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=/usr/bin/x86_64-w64-mingw32-gcc cargo build --release --target x86_64-pc-windows-gnu --bin desk-pet`
   → `target/x86_64-pc-windows-gnu/release/desk-pet.exe`，产物 SHA-256 见证据
   目录 `SHA256SUMS.txt`；`cargo metadata` 中三个 vendored 包
   `source = null`、`manifest_path` 指向克隆内 `vendor/…`。
4. **不访问平台仓路径**：在构建/测试时用 mount namespace 把平台仓路径遮蔽
   为空目录后重跑（见证据 `clean-build/`），结果不变。

## 7. 陷阱 / 须知

- **vendor 不是 workspace 成员**：根 `[workspace] exclude = ["vendor"]`。
  它们只作为 path 依赖参与构建；`cargo test` 只跑桌宠包本身。若把 exclude
  去掉，Cargo 会把它们自动吸成成员并跑它们的测试（`l2d` 的测试需要平台仓
  `assets/models/` 资产，会失败）——**不要**去这个 exclude。
- **l2d 自己的 tests/examples** 依赖平台仓模型资产，本仓不提供、不在门禁里；
  不要用 `cargo test --manifest-path vendor/l2d/Cargo.toml` 当门禁。
- **锁文件**：path 依赖在 `Cargo.lock` 里没有 `source` 行，这是正常的；
  `cargo test --locked` 可用。手工改 `Cargo.toml` 后务必让 Cargo 重算锁。
- **离线构建**：`cargo metadata --offline` / `cargo test --offline` 在本机
  cargo cache 齐全时可用；新机器仍需要拉 crates.io 与 ayagami git pin
  （与 vendor 前相同）。
- **可复现性校验**：`bash vendor/verify.sh` 用 `vendor/SHA256SUMS` 校验
  vendor 内容；与平台仓的字节一致性只能在持有平台仓时复核（命令见各
  `VENDOR.md`）。

## 8. 历史（pin 记录）

原 `file` 本地仓库 git pin 形态的历史（保留供追溯）：

- M1R `5470871705a644a5c1447c524e509be051369c47` →
  M1R2 `490be51f…` → M1R3 `8282f882…` → **D4 `3a92b002e5b469e2cc11147faa6fab14c65cc07e`**（2026-11-25）。
- 协议 2：`8dee44b6347ff802d356cd412d79f0d5a589ea06`（2026-11-29）。
- **2026-11-30（本轮）**：三条依赖转 `vendor/` 冻结副本（内容 rev 不变），
  本仓不再引用平台仓路径。此后升级见 `5。
