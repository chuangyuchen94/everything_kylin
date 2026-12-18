#!/usr/bin/env bash
# Qt5 界面无头冒烟测试：启动守护进程，用界面自测模式执行带过滤语法的查询，
# 检查结果模型和截图输出。需要 Linux 和可用的 DISPLAY；没有 DISPLAY 时
# 优先用 xvfb-run，其次 QT_QPA_PLATFORM=offscreen。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DAEMON="$BIN_DIR/ksearchd"
CTL="$BIN_DIR/ksearchctl"
GUI="$BIN_DIR/ksearchgui"

for bin in "$DAEMON" "$CTL" "$GUI"; do
    if [ ! -x "$bin" ]; then
        echo "找不到可执行文件: $bin" >&2
        exit 2
    fi
done

TMP="$(mktemp -d)" || exit 2
ROOT="$TMP/root"
DATA="$TMP/data"
SOCK="$TMP/daemon.sock"
LOG="$TMP/daemon.log"
PID=""

cleanup() {
    if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
        "$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || true
        sleep 0.2
        kill "$PID" 2>/dev/null || true
        wait "$PID" 2>/dev/null || true
    fi
    rm -rf -- "$TMP"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    echo "--- daemon.log ---" >&2
    cat "$LOG" >&2 2>/dev/null || true
    exit 1
}

mkdir -p "$ROOT/sub" "$ROOT/报告文件夹"
printf 'x' > "$ROOT/报告.pdf"
printf 'x' > "$ROOT/报告草稿.txt"
printf 'x' > "$ROOT/sub/项目报告.docx"
printf 'x' > "$ROOT/报告文件夹/inside.txt"

"$DAEMON" --root "$ROOT" --data-dir "$DATA" --socket "$SOCK" \
    --reconcile-interval-secs 0 >"$LOG" 2>&1 &
PID=$!
for i in $(seq 1 100); do
    [ -S "$SOCK" ] && break
    sleep 0.1
done
[ -S "$SOCK" ] || fail "守护进程没有创建 socket"

run_gui() {
    if [ -n "${DISPLAY:-}" ]; then
        "$GUI" "$@"
    elif command -v xvfb-run >/dev/null 2>&1; then
        xvfb-run -a "$GUI" "$@"
    else
        QT_QPA_PLATFORM=offscreen "$GUI" "$@"
    fi
}

output="$(run_gui --socket "$SOCK" --self-test --pattern 'type:file 报告 !草稿' --screenshot "$TMP/gui.png" 2>"$TMP/gui.err")"
status=$?
if [ "$status" -ne 0 ]; then
    fail "界面自测失败 (exit $status): $(cat "$TMP/gui.err" 2>/dev/null)"
fi
echo "$output" | grep -q '^count=2$' || fail "过滤查询结果数量不是 2: $output"
[ -s "$TMP/gui.png" ] || fail "没有生成界面截图"
echo "PASS 界面自测：过滤查询返回 2 条并生成截图"

output="$(run_gui --socket "$SOCK" --self-test --pattern 'type:dir 报告' 2>>"$TMP/gui.err")"
status=$?
if [ "$status" -ne 0 ]; then
    fail "目录查询自测失败 (exit $status)"
fi
echo "$output" | grep -q '^count=1$' || fail "目录查询结果数量不是 1: $output"
echo "$output" | grep -q '报告文件夹' || fail "目录查询结果不是 报告文件夹: $output"
echo "PASS 界面自测：目录结果"

output="$(run_gui --socket "$SOCK" --self-test-help --screenshot "$TMP/help.png" 2>"$TMP/gui.err")"
status=$?
if [ "$status" -ne 0 ]; then
    fail "帮助手册自测失败 (exit $status): $(cat "$TMP/gui.err" 2>/dev/null)"
fi
echo "$output" | grep -q '^help_loaded=1$' || fail "内嵌使用手册没有加载: $output"
[ -s "$TMP/help.png" ] || fail "没有生成帮助窗口截图"
echo "PASS 界面自测：内嵌使用手册可加载、锚点可跳转并生成截图"

"$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || true
sleep 0.2
kill "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
PID=""
echo "ALL PASS"
