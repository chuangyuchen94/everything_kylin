#!/usr/bin/env bash
# 阶段 1b 回归测试：快照复用 + 目录 mtime 对账。
#
# 场景：
#   1. 首次启动全量建快照，确认基础查询；
#   2. 关闭守护进程，在停机期间创建/删除/改名文件、创建新目录树；
#   3. 用同一个数据目录重启，确认复用 generation=1 的快照（不触发全量重建），
#      只靠启动对账发现停机期间的变化；
#   4. 等待周期对账的日志出现；
#   5. 手动重建后 generation=2，覆盖层清空；
#   6. 再次重启，确认直接复用 generation=2 的快照。
# 只在 mktemp -d 的临时目录里操作，需要 Linux。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
DAEMON="$BIN_DIR/ksearchd"
CTL="$BIN_DIR/ksearchctl"

if [ ! -x "$DAEMON" ] || [ ! -x "$CTL" ]; then
    echo "找不到可执行文件: $DAEMON 或 $CTL" >&2
    exit 2
fi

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

query() {
    "$CTL" --socket "$SOCK" query "$@"
}

query_has() {
    local needle="$1"
    shift
    query "$@" 2>/dev/null | grep -Fq -- "$needle"
}

query_lacks() {
    local needle="$1"
    shift
    if query "$@" 2>/dev/null | grep -Fq -- "$needle"; then
        return 1
    fi
    return 0
}

status_value() {
    "$CTL" --socket "$SOCK" status 2>/dev/null | awk -F= -v k="$1" '$1 == k { print $2; exit }'
}

start_daemon() {
    "$DAEMON" --root "$ROOT" --data-dir "$DATA" --socket "$SOCK" \
        --reconcile-interval-secs 1 --periodic-reindex-secs 0 \
        --reindex-threshold 1000 >>"$LOG" 2>&1 &
    PID=$!
    if ! wait_for 20 test -S "$SOCK"; then
        fail "守护进程 20 秒内没有创建 socket"
    fi
    if ! wait_for 10 daemon_ready; then
        fail "守护进程启动后不可查询"
    fi
}

daemon_ready() {
    [ "$(status_value rebuilding)" = "false" ]
}

stop_daemon() {
    "$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || fail "shutdown 请求失败"
    if ! wait_for 10 bash -c "! kill -0 $PID 2>/dev/null"; then
        fail "守护进程没有退出"
    fi
    PID=""
}

rebuild_finished() {
    [ "$(status_value rebuilding)" = "false" ] && [ "$(status_value overlay_entries)" = "0" ]
}

mkdir -p "$ROOT/sub"
printf 'alpha' > "$ROOT/alpha_report.txt"
printf 'beta' > "$ROOT/sub/beta_report.txt"
printf 'stable' > "$ROOT/stable.txt"

# 1. 首次启动：应走全量构建
start_daemon
grep -q "no reusable snapshot; building initial index" "$LOG" || fail "首次启动没有走全量构建"
[ "$(status_value generation)" = "1" ] || fail "首次启动 generation 不是 1"
[ "$(status_value base_files)" = "3" ] || fail "首次 base_files 不是 3"
query_has "alpha_report.txt" alpha_report || fail "首次查询缺 alpha_report"
echo "PASS 首次启动全量构建"

# 2. 停机，在停机期间修改文件系统
stop_daemon
[ -f "$DATA/base-1.kidx" ] || fail "缺少 base-1.kidx"
[ -f "$DATA/dirs-1.state" ] || fail "缺少 dirs-1.state"
rm "$ROOT/alpha_report.txt"
printf 'gamma' > "$ROOT/gamma_new.txt"
mkdir -p "$ROOT/newdir/nested"
printf 'deep' > "$ROOT/newdir/nested/newdeep.txt"
mv "$ROOT/sub/beta_report.txt" "$ROOT/sub/renamed_beta.txt"
echo "PASS 停机期间完成文件系统修改"

# 3. 重启：复用 generation=1 快照，启动对账发现变化
start_daemon
grep -q "reusing snapshot generation=1" "$LOG" || fail "重启没有复用 generation=1 快照"
grep -q "startup_reconcile" "$LOG" || fail "启动日志缺少 startup_reconcile"
[ "$(status_value generation)" = "1" ] || fail "复用快照重启后 generation 不应变化"
[ "$(status_value base_files)" = "3" ] || fail "复用快照后 base_files 不应重建"
overlay_count="$(status_value overlay_entries)"
[ -n "$overlay_count" ] && [ "$overlay_count" -gt 0 ] || fail "启动对账没有在覆盖层留下变化"
query_has "gamma_new.txt" gamma_new || fail "停机期间新建的文件没有被对账发现"
query_has "renamed_beta.txt" renamed_beta || fail "停机期间改名的文件没有被对账发现"
query_lacks "beta_report.txt" beta_report || fail "改名后的旧文件名仍然存在"
query_has "newdeep.txt" newdeep || fail "停机期间新建目录里的文件没有被发现"
query_lacks "alpha_report.txt" alpha_report || fail "停机期间删除的文件仍然存在"
query_has "stable.txt" stable || fail "未变化的文件丢失"
echo "PASS 快照复用 + 启动对账"

# 4. 周期对账：创建文件后等待超过一个对账周期，日志里应出现 reconcile 记录
printf 'periodic' > "$ROOT/periodic_probe.txt"
sleep 2.2
grep -q "\[ksearchd\] reconcile:" "$LOG" || fail "周期对账没有运行（日志无 reconcile: 记录）"
query_has "periodic_probe.txt" periodic_probe || fail "周期对账后新文件查不到"
echo "PASS 周期目录对账"

# 5. 手动重建后 generation=2，覆盖层清空
"$CTL" --socket "$SOCK" reindex >/dev/null 2>&1 || fail "reindex 请求失败"
if ! wait_for 20 rebuild_finished; then
    fail "reindex 没有完成或覆盖层没有清空"
fi
[ "$(status_value generation)" = "2" ] || fail "重建后 generation 不是 2"
[ "$(status_value base_files)" = "5" ] || fail "重建后 base_files 不是 5"
query_has "gamma_new.txt" gamma_new || fail "重建后 gamma_new 丢失"
query_has "periodic_probe.txt" periodic_probe || fail "重建后 periodic_probe 丢失"
query_has "stable.txt" stable || fail "重建后 stable 丢失"
query_lacks "alpha_report.txt" alpha_report || fail "重建后已删除文件又出现"
query_lacks "beta_report.txt" beta_report || fail "重建后旧文件名又出现"
echo "PASS 重建并生成 generation=2 快照"

# 6. 再重启，复用 generation=2 快照
stop_daemon
[ -f "$DATA/dirs-2.state" ] || fail "缺少 dirs-2.state"
start_daemon
grep -q "reusing snapshot generation=2" "$LOG" || fail "再次重启没有复用 generation=2 快照"
[ "$(status_value generation)" = "2" ] || fail "再次重启后 generation 不是 2"
[ "$(status_value base_files)" = "5" ] || fail "再次重启后 base_files 不是 5"
query_has "gamma_new.txt" gamma_new || fail "再次重启后 gamma_new 丢失"
query_has "periodic_probe.txt" periodic_probe || fail "再次重启后 periodic_probe 丢失"
echo "PASS 再次重启复用 generation=2 快照"

stop_daemon
echo "ALL PASS"
