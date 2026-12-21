#!/usr/bin/env bash
# 兼容旧命令：setup.sh 转发到同目录的 install.sh。
set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
if [ ! -f "$SCRIPT_DIR/install.sh" ]; then
    echo "错误: 找不到 $SCRIPT_DIR/install.sh" >&2
    exit 2
fi
exec bash "$SCRIPT_DIR/install.sh" "$@"
