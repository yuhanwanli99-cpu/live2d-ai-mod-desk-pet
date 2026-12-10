# VENDOR — l2d

本目录是平台仓 crate `l2d`（Live2D 皮套格式 / 兼容报告 / 离屏渲染封装）的
**冻结副本**，不是本仓源码。它经 `ayagami-render` 拉进 `wgpu 29`，是桌宠窗
画皮套的依赖。

| 项 | 值 |
| --- | --- |
| 来源仓库 | 平台仓 `Live2D-Ai-companion` |
| 取件时盘点 HEAD | `68a14cae938317711351fcb4134f407deccd99eb`（2026-11-29） |
| 内容来源 rev | `3a92b002e5b469e2cc11147faa6fab14c65cc07e`（2026-11-25，`refactor(desk-pet)!: D4 主链事件不再携带 turn`） |
| vendor 版本 | `0.7.0-rc.1`（该 rev 平台 `workspace.package.version`） |
| 许可 | **MIT OR Apache-2.0**（同目录 `LICENSE-MIT` / `LICENSE-APACHE`，上游兼容第三方部分，不按 AGPL 重新授权） |
| 内容 | `src/` 20 个文件 + `tests/` 4 + `examples/` 2 + `README.md` + 双许可，以该 rev 为基线；本地读回移植见下文 |

## 本目录相对上游的改动

1. `Cargo.toml`：`version` / `edition` / `rust-version` / `authors` 的
   workspace 继承显式展开；`[lints] workspace = true` 展开为
   `unsafe_code = "deny"` / `clippy::all = "warn"`。
   **外部依赖保持原样**：`ayagami` / `ayagami-render` 的 git pin
   `640ae4b10bad8def1adcacdada4f8241b484c169`、`wgpu = "29"`、
   `glam = "0.33"`、`pollster = "0.3"`、`image = "0.25"` 一个没动。
2. 新增本文件 `VENDOR.md`。
3. 桌宠渲染复审将主仓 `0cb8138f` 的 `renderer/readback.rs`（Git blob
   `c897af913139b7788acf55957e17a69efc3728b7`）移植到本版本。只调整
   `renderer/mod.rs` 和 `renderer/offscreen.rs` 接入复用缓冲和分段计时。
   其他源码、依赖版本和许可保持原样。

## 查询 / 校验

- 与平台仓对账：逐文件 `git hash-object` 对
  `git ls-tree -r <rev> crates/l2d`。
- 仓内校验：`bash vendor/verify.sh`。
- 平台仓 HEAD `68a14cae` 与取件 rev 对本 crate 的差异：仅多一个
  `examples/render_smoke.rs`（2026-11-27 之后新增的示例，**未** vendor；
  不属于构建面，桌面端只链接 lib）。
- `tests/` / `examples/` 依赖平台仓 `assets/models/` 的模型文件；本仓
  干净检出不含这些资产，故 **不在本仓跑 l2d 自己的测试**（vendor 不是
  workspace 成员，`cargo test` 本就不会跑它们）。

升级方法见 `../README.md`；Ayagami pin 的升级另需重走平台仓的 bakeoff 验证。
