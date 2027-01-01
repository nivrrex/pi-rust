#!/bin/sh
# 生成公开快照：只保留最终代码与最终状态文档。
#
# 排除项：
# - AGENTS.md、PLAN.md、notes/、docs/evidence/、docs/overflow-recovery-review.md：
#   开发协作约束、计划与工作过程记录，不进入公开仓库；
# - golden/_rejected、golden/INDEX.md、tools/windows/RECHECK.md：录制/发布过程产物；
# - tools/deploy：本机部署脚本（含本机目标表）。
#
# 用法：make-snapshot.sh <空目录>
set -eu
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
OUT=${1:?用法: make-snapshot.sh <空目录>}
mkdir -p "$OUT"
git -C "$ROOT" archive --format=tar HEAD | tar -x -C "$OUT"
rm -rf "$OUT/AGENTS.md" "$OUT/PLAN.md" "$OUT/notes" "$OUT/docs/evidence" \
  "$OUT/docs/overflow-recovery-review.md" "$OUT/golden/_rejected" "$OUT/golden/INDEX.md" \
  "$OUT/tools/deploy" "$OUT/tools/windows/RECHECK.md"
cd "$OUT"
git init -q
git add -A
git -c user.name=pi-rs -c user.email=pi-rs@localhost commit -q -m "pi-rs 0.87.1 public snapshot"
git rev-parse HEAD
