#!/usr/bin/env bash
# 校验 vendor/ 冻结副本与 vendor/SHA256SUMS 一致。
# 用法：在任意目录执行 `bash vendor/verify.sh`（脚本自带 cd 到仓根）。
set -euo pipefail
cd "$(dirname "$0")/.."
sha256sum -c vendor/SHA256SUMS
