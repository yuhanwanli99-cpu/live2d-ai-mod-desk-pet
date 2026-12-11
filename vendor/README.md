# vendor/ — 三个契约 crate 的冻结副本

本目录是桌宠仓**独立构建**所需的三个平台仓 crate 的**逐字节冻结副本**
（2026-11-30，M4/F1 收口 P3）。它们只作为根 `Cargo.toml` 里的 `path` 依赖
参与构建；根清单的 `[workspace]` 用 `exclude = ["vendor"]` 把它们排除在
workspace 成员之外（本仓 `cargo test` 只跑桌宠包本身，不跑这里的测试）。

## 清单

| 目录 | crate | vendor 版本 | 内容来源 rev（平台仓） | 许可 |
| --- | --- | --- | --- | --- |
| `live2d-ai-mod-system/` | `live2d-ai-mod-system` | `0.7.0-rc.1` | `3a92b002e5b469e2cc11147faa6fab14c65cc07e` | AGPL-3.0-only |
| `live2d-ai-mod-protocol/` | `live2d-ai-mod-protocol` | `0.8.0-rc.3` | `8dee44b6347ff802d356cd412d79f0d5a589ea06` | AGPL-3.0-only |
| `l2d/` | `l2d` | `0.7.0-rc.1` | `3a92b002e5b469e2cc11147faa6fab14c65cc07e` | MIT OR Apache-2.0 |

- **来源仓库**：平台仓 `Live2D-Ai-companion`；取件时盘点 HEAD =
  `68a14cae938317711351fcb4134f407deccd99eb`（2026-11-29）。
- **内容性质**：源码等文件与上表 rev 的 `crates/<crate>/` **逐字节一致**
  （vendoring 时 `git hash-object` 对 `git ls-tree -r <rev>` 逐文件校验：
  上游 51 个文件中 **48 个**字节一致；另 3 个 `Cargo.toml` 只显式化 workspace 字段）。
- **冻结副本初始化时的改动**：各 `Cargo.toml` 把平台仓 workspace 继承字段
  （version / edition / rust-version / authors / license / lints）显式展开；
  另新增各目录的 `VENDOR.md`（来源说明）与两个 AGPL crate 的 `LICENSE`
  全文副本（平台仓根 `LICENSE` 的拷贝）。初始化时未改源码。
- **外部依赖不在 vendor 内**：`l2d` 的 `ayagami` / `ayagami-render`
  （上游 git pin `640ae4b1…`）与 `wgpu 29` / `glam` / `pollster` /
  `image` 等仍走上游与 crates.io；`live2d-ai-mod-system` /
  `live2d-ai-mod-protocol` 只用 `serde` / `serde_json` / `log`。
- **只 vendor 这三只**：平台仓其它 crate（`live2d-ai-core` /
  `live2d-ai-desktop` / `live2d-ai-runtime` / `l2d-preset` /
  `l2d-wasm-demo` / 其它 Mod）**不**拷进来。

桌宠渲染复审后，`l2d` 的三处渲染文件采用了本体已有的读回复用实现。变更和来源见
[l2d/VENDOR.md](l2d/VENDOR.md)。其余源码仍使用上表的冻结版本。

## 为什么 vendor（而不是 git pin / path 指平台仓）

1. **干净检出即可构建**：机器上不需要平台仓 checkout，也不需要 `file` 本地仓库
   源可解析；`cargo test` / 交叉出包在换机、fork、CI 上都成立。
2. **不受平台仓分支 / 工作树 / 路径漂移影响**：原 `file` 本地仓库 git pin 依赖
   平台仓里该 rev 仍可达；平台仓被 GC、改名或换路径，构建即失败。
3. **协议 2 形状冻结**：`live2d-ai-mod-protocol` 的字段与错误码就是协议
   本身；冻结在副本里可评审（**改它 = 改协议**，须走协议评审，不在本仓
   悄悄改）。
4. **代价**：升级是显式动作（见下），必须同步版本号、`Cargo.lock` 与证据。

## 如何升级（显式动作，一次一个 crate）

```bash
# 0) 在平台仓取目标 rev 的 full SHA（必须是已提交、可构建的提交，不是工作树）
PLATFORM_REPO='<平台仓 clone 路径>'
REV='<目标 full SHA>'

# 1) 清空并重取单 crate（--strip-components=1 保留 crates/<name>/ 下一层）
rm -rf vendor/<crate>
git -C "$PLATFORM_REPO" archive "$REV" "crates/<crate>" \
  | tar -x -C vendor --strip-components=1

# 2) 用平台仓该 rev 根 Cargo.toml 的 [workspace.package] / [workspace.lints]
#    显式化 vendor/<crate>/Cargo.toml：version / edition / rust-version /
#    authors / license / lints。版本号取该 rev 的 workspace.package.version，
#    不得手编；保留文件头 VENDOR 注释并更新 rev。

# 3) 同步更新来源说明：vendor/<crate>/VENDOR.md、本文件、docs/DEPENDENCIES.md、
#    README.md（如涉及 s6 出包说明也同步 docs/s6-standalone-runtime.md）

# 4) 重生成锁文件，确认只动了这三个 package 的 source/version 条目
cargo metadata --format-version 1 >/dev/null   # 或 cargo generate-lockfile

# 5) 重新生成完整性清单并校验（在仓根执行）
find vendor -type f ! -name SHA256SUMS -print0 | sort -z | xargs -0 sha256sum > vendor/SHA256SUMS
bash vendor/verify.sh

# 6) 干净检出（无平台仓、空 target）跑门禁与出包，证据落
#    artifacts/final-close-20261130/desk-pet-deps/
cargo test
DESK_PET_PKG_VERSION=2.0.0 \
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc \
  cargo build --release --target x86_64-pc-windows-gnu --bin desk-pet
```

升级记录写进提交信息（旧 rev → 新 rev、为什么升、验证结果）；**不要**在
vendor 里手改协议字段 / 类型 / 错误码，也不要为了本地编译改依赖版本。

## 完整性校验

- `vendor/SHA256SUMS`：本目录全部文件（不含自身）的 sha256，路径相对仓根。
  校验：`bash vendor/verify.sh`（等价于在仓根 `sha256sum -c vendor/SHA256SUMS`）。
- 与平台仓的字节一致性在 vendoring 时校验并留证（`git hash-object` 逐文件
  对 `git ls-tree -r <rev>`：上游 51 个文件中 48 个字节一致，3 个 `Cargo.toml` 为规则修改）；干净检出无法也不应访问平台仓，
  故 CI 只跑上面的 sha256 校验。
- `vendor/SHA256SUMS` 自身不在清单里；`VENDOR.md` / `LICENSE` /
  `Cargo.toml` 作为本目录的文件一并入清单（它们就是提交内容）。

## vendor 副本自带的测试 / examples

`l2d` 的 `tests/` 与 `examples/` 依赖平台仓 `assets/models/` 的模型文件。
`vendor` 不是本仓 workspace 成员，`cargo test` 不会跑它们；**不要**用
`cargo test --manifest-path vendor/l2d/Cargo.toml` 当门禁（缺资产会失败）。
需要跑 l2d 自己的测试时，回平台仓对应 rev 里跑。

协议 2 兼容增量从主仓 ac2fd23b3c9c90aaaf8b09067a3a222681294b4c 同步。同步文件为协议 src/lib.rs、mod-system src/frontend.rs，其余文件沿用上表基线。
