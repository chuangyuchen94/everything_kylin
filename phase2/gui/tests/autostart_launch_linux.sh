#!/usr/bin/env bash
# 验证：守护进程开机自启项安装/卸载、单实例锁、GUI 自动拉起守护进程 + 后台查询线程。
# 需要 ksearchd / ksearchctl / ksearchgui 位于同一目录，Linux + X11（或 xvfb-run）。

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
CONF="$TMP/ksearch.ini"
XDG_CONFIG="$TMP/xdg-config"
FAKE_HOME="$TMP/home"
LOG="$TMP/daemon.log"
PID=""

cleanup() {
    if [ -S "$SOCK" ]; then
        "$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || true
    fi
    if [ -n "$PID" ] && kill -0 "$PID" 2>/dev/null; then
        kill "$PID" 2>/dev/null || true
        wait "$PID" 2>/dev/null || true
    fi
    rm -rf -- "$TMP"
}
trap cleanup EXIT

fail() {
    echo "FAIL: $*" >&2
    [ -f "$LOG" ] && { echo "--- daemon.log ---" >&2; cat "$LOG" >&2; }
    exit 1
}

wait_for() {
    local seconds="$1"
    shift
    local attempts=$((seconds * 10))
    local i=0
    while [ "$i" -lt "$attempts" ]; do
        if "$@" >/dev/null 2>&1; then
            return 0
        fi
        sleep 0.1
        i=$((i + 1))
    done
    return 1
}

mkdir -p "$ROOT/sub" "$DATA" "$XDG_CONFIG" "$FAKE_HOME"
printf 'x' > "$ROOT/报告.pdf"
printf 'x' > "$ROOT/sub/报告二.txt"
printf 'x' > "$ROOT/notes.txt"

cat > "$CONF" <<EOF
[general]
data_dir = $DATA
socket = $SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000

[root]
path = $ROOT
EOF

# 1. 守护进程自启动项的安装与卸载
XDG_CONFIG_HOME="$XDG_CONFIG" HOME="$FAKE_HOME" "$DAEMON" --config "$CONF" --install-autostart >"$TMP/install.out" 2>&1 \
    || fail "安装守护进程自启动失败: $(cat "$TMP/install.out")"
DESKTOP="$XDG_CONFIG/autostart/ksearchd.desktop"
[ -f "$DESKTOP" ] || fail "没有生成 $DESKTOP"
grep -q '^Exec=' "$DESKTOP" || fail "desktop 文件缺少 Exec"
grep -q -- '--config' "$DESKTOP" || fail "desktop 文件没有保留 --config 参数"
grep -q -- "$CONF" "$DESKTOP" || fail "desktop 文件的 Exec 没有包含配置文件路径"
XDG_CONFIG_HOME="$XDG_CONFIG" HOME="$FAKE_HOME" "$DAEMON" --uninstall-autostart >/dev/null 2>&1 \
    || fail "卸载守护进程自启动失败"
[ ! -f "$DESKTOP" ] || fail "卸载后自启动文件仍然存在"
echo "PASS 守护进程自启安装与卸载"

# 2. 单实例锁：同一个数据目录不能启动第二个守护进程
"$DAEMON" --config "$CONF" >"$LOG" 2>&1 &
PID=$!
wait_for 10 test -S "$SOCK" || fail "守护进程没有创建 socket"
if "$DAEMON" --config "$CONF" >"$TMP/second.out" 2>&1; then
    fail "同一数据目录启动第二个守护进程本应失败"
fi
grep -q "已有守护进程在运行或启动中" "$TMP/second.out" || fail "第二次启动没有给出单实例锁错误: $(cat "$TMP/second.out")"
"$CTL" --socket "$SOCK" status >/dev/null 2>&1 || fail "第二个进程失败后原守护进程不可用"
"$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || true
wait_for 10 bash -c "! kill -0 $PID 2>/dev/null" || true
PID=""
echo "PASS 单实例锁"

# 3. GUI 自动拉起守护进程 + 后台查询线程
run_gui() {
    if [ -n "${DISPLAY:-}" ]; then
        "$GUI" "$@"
    elif command -v xvfb-run >/dev/null 2>&1; then
        xvfb-run -a "$GUI" "$@"
    else
        QT_QPA_PLATFORM=offscreen "$GUI" "$@"
    fi
}

output="$(run_gui --self-test-launch --socket "$SOCK" --daemon "$DAEMON" --config "$CONF" \
    --pattern 'type:file 报告' 2>"$TMP/gui-launch.err")"
status=$?
if [ "$status" -ne 0 ]; then
    fail "GUI 自动拉起守护进程自测失败 (exit $status): $(cat "$TMP/gui-launch.err" 2>/dev/null)"
fi
echo "$output" | grep -q '^count=2$' || fail "GUI 自动拉起后的异步查询结果不是 2 条: $output"
[ -S "$SOCK" ] || fail "GUI 没有拉起守护进程（socket 不存在）"
"$CTL" --socket "$SOCK" status >/dev/null 2>&1 || fail "GUI 拉起的守护进程不可查询"
echo "PASS GUI 自动拉起守护进程"

# 4. 已有守护进程时，GUI 后台异步自测直接连上
output="$(run_gui --self-test-async --socket "$SOCK" --pattern '报告' 2>"$TMP/gui-async.err")"
status=$?
if [ "$status" -ne 0 ]; then
    fail "GUI 后台异步查询自测失败 (exit $status): $(cat "$TMP/gui-async.err" 2>/dev/null)"
fi
echo "$output" | grep -q '^count=2$' || fail "GUI 后台异步查询结果不是 2 条: $output"
echo "PASS GUI 后台查询线程"

"$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || true
wait_for 10 test ! -S "$SOCK" || true
echo "ALL PASS"
