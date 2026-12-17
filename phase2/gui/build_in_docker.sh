#!/usr/bin/env bash
# 在本地 Docker 里构建 Qt5 界面（ubuntu:20.04 + Qt 5.12.8，glibc 2.31）。
set -euo pipefail
# Windows Git Bash 下防止 /work 被自动转换成 Windows 路径；Linux 上无影响。
export MSYS_NO_PATHCONV=1

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
IMAGE="${KSEARCH_QT_IMAGE:-ksearch-qt-builder:20.04}"

docker build -t "$IMAGE" -f "$SCRIPT_DIR/docker/Dockerfile" "$SCRIPT_DIR/docker"
docker run --rm -v "$REPO_ROOT:/work" -w /work/phase2/gui "$IMAGE" \
    bash -lc 'cmake -S . -B build -DCMAKE_BUILD_TYPE=Release && cmake --build build -j"$(nproc)"'

echo "构建完成: $SCRIPT_DIR/build/ksearchgui"
