#!/usr/bin/env bash
# scripts/ohmyrust-audit.sh —— 用 ohmyrust 做零编译静态审计（可选工具，缺失时跳过）。
#
# 门禁口径：**只对 errors 失败**（ohmyrust 退出码 2）。warnings 只打印不拦截，
# 因为本仓余下的 warning 都是有意的架构选择，理由见 `notes/local/ohmyrust-audit.md`
# 与入库的 `.ohmyrust/project.json`。
#
# 找二进制顺序：$OHMYRUST_BIN → PATH 里的 ohmyrust → 跳过（exit 0，并说明原因）。
set -uo pipefail

cd "$(dirname "$0")/.." || exit 2

BIN="${OHMYRUST_BIN:-}"
if [ -z "$BIN" ]; then
  if command -v ohmyrust >/dev/null 2>&1; then
    BIN="$(command -v ohmyrust)"
  else
    echo "ohmyrust-audit: 跳过（未安装 ohmyrust；cargo install ohmyrust 或设 OHMYRUST_BIN）"
    exit 0
  fi
fi

"$BIN" audit --cwd . "$@"
status=$?
case "$status" in
  0) echo "ohmyrust-audit: OK（无 errors）" ;;
  2) echo "ohmyrust-audit: FAILED（有 errors，见上面的 [ERROR] 行）" ;;
  *) echo "ohmyrust-audit: 工具异常退出（code=$status）" ;;
esac
exit "$status"
