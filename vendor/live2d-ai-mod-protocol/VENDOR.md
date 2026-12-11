# VENDOR — live2d-ai-mod-protocol

本目录是平台仓 crate `live2d-ai-mod-protocol` 的**冻结副本**，不是本仓源码。
**协议 2 的形状就冻结在这份源码里**：字段 / 类型 / 错误码不得在 vendor 副本
里改；改它 = 改协议，须走协议评审。

| 项 | 值 |
| --- | --- |
| 来源仓库 | 平台仓 `Live2D-Ai-companion` |
| 取件时盘点 HEAD | `68a14cae938317711351fcb4134f407deccd99eb`（2026-11-29） |
| 内容来源 rev | `8dee44b6347ff802d356cd412d79f0d5a589ea06`（2026-11-29，`feat(protocol): 进程型 Mod 能力协议 2 契约`） |
| vendor 版本 | `0.8.0-rc.3`（该 rev 平台 `workspace.package.version`） |
| 许可 | **AGPL-3.0-only**（同目录 `LICENSE` = 平台仓根 `LICENSE` 全文拷贝） |
| 内容 | `src/lib.rs` 与上表 rev 逐字节一致；`Cargo.toml` 仅显式化 workspace 字段 |

## 本目录相对上游的改动

1. `Cargo.toml`：`version` / `edition` / `rust-version` / `license` /
   `authors` 的 workspace 继承显式展开；`[lints] workspace = true` 展开为
   `unsafe_code = "deny"` / `clippy::all = "warn"`。
2. 新增本文件 `VENDOR.md` 与 `LICENSE`。
3. **`src/` 未改任何字节**（协议字段 / 类型 / 错误码逐字保留）。

## 查询 / 校验

- 与平台仓对账：`git hash-object vendor/live2d-ai-mod-protocol/src/lib.rs`
  应等于 `git -C "$PLATFORM_REPO" ls-tree -r <rev> crates/live2d-ai-mod-protocol`
  的 blob SHA。
- 仓内校验：`bash vendor/verify.sh`。
- 平台仓 HEAD `68a14cae` 与取件 rev 对本 crate 的差异：**无**。

升级方法见 `../README.md`；协议变更另见平台仓 `DESIGN-protocol-2-v1.md`。

2026-12-11 协议 2 兼容增量来自主仓 ac2fd23b3c9c90aaaf8b09067a3a222681294b4c。更新文件与主仓提交逐字节校验，其余文件沿用上表基线。
