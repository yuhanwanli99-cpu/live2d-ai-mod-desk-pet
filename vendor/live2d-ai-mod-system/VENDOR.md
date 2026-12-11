# VENDOR — live2d-ai-mod-system

本目录是平台仓 crate `live2d-ai-mod-system` 的**冻结副本**，不是本仓源码。

| 项 | 值 |
| --- | --- |
| 来源仓库 | 平台仓 `Live2D-Ai-companion` |
| 取件时盘点 HEAD | `68a14cae938317711351fcb4134f407deccd99eb`（2026-11-29） |
| 内容来源 rev | `3a92b002e5b469e2cc11147faa6fab14c65cc07e`（2026-11-25，`refactor(desk-pet)!: D4 主链事件不再携带 turn`） |
| vendor 版本 | `0.7.0-rc.1`（该 rev 平台 `workspace.package.version`） |
| 许可 | **AGPL-3.0-only**（同目录 `LICENSE` = 平台仓根 `LICENSE` 全文拷贝） |
| 内容 | `src/` 18 个文件与上表 rev 逐字节一致；`Cargo.toml` 仅显式化 workspace 字段（见下） |

## 本目录相对上游的改动

1. `Cargo.toml`：`version.workspace` / `edition.workspace` /
   `rust-version.workspace` / `authors.workspace` 显式展开为平台
   `[workspace.package]` 的值；`[lints] workspace = true` 展开为平台
   `[workspace.lints]` 的 `unsafe_code = "deny"` / `clippy::all = "warn"`。
2. 新增本文件 `VENDOR.md` 与 `LICENSE`。
3. **`src/` 未改任何字节。**

## 查询 / 校验

- 与平台仓对账（vendoring 时已做，可复核）：对每个文件
  `git hash-object vendor/live2d-ai-mod-system/<rel>` 应等于
  `git -C "$PLATFORM_REPO" ls-tree -r <rev> crates/live2d-ai-mod-system`
  里对应 blob SHA。
- 仓内校验：`bash vendor/verify.sh`（sha256 清单）。
- 平台仓 HEAD `68a14cae` 与取件 rev 对本 crate 的差异：**无**（`git diff`
  为空——本 crate 自 D4 收口后未再变更）。

升级方法见 `../README.md`。**不要在这里手改源码**；本 crate 是宿主—Mod
系统契约的实现面。

2026-12-11 协议 2 兼容增量来自主仓 ac2fd23b3c9c90aaaf8b09067a3a222681294b4c。更新文件与主仓提交逐字节校验，其余文件沿用上表基线。
