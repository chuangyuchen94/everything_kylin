#!/usr/bin/env bash
# 阶段 1 守护进程冒烟测试：在临时目录里启动 daemon，验证建索引、查询、
# inotify 增量新增/改名/删除、目录改名/删除、自动/手动重建和优雅退出。
# 不访问真实用户数据；需要 Linux（inotify + Unix socket）。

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
DATA="$ROOT/.ksearch-data"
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
    # wait_for <秒> <命令...>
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
    # query_has <匹配文本> <查询文本...>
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

rebuild_finished() {
    [ "$(status_value rebuilding)" = "false" ] && [ "$(status_value reindex_count)" = "1" ] \
        && [ "$(status_value overlay_entries)" = "0" ]
}

mkdir -p "$ROOT/sub"
printf 'alpha' > "$ROOT/alpha_report.txt"
printf 'beta' > "$ROOT/sub/beta_report.txt"

"$DAEMON" --root "$ROOT" --data-dir "$DATA" --socket "$SOCK" \
    --reindex-threshold 1000 --periodic-reindex-secs 0 >"$LOG" 2>&1 &
PID=$!

if ! wait_for 10 test -S "$SOCK"; then
    fail "守护进程 10 秒内没有创建 socket"
fi
echo "PASS 启动并创建 socket"

query_has "alpha_report.txt" report || fail "初始查询没有 alpha_report"
query_has "beta_report.txt" report || fail "初始查询没有 beta_report"
# 选项出现在查询文本之后也必须可用（客户端参数解析回归）
query_has "beta_report.txt" report --mode substring --limit 5 || fail "查询选项在文本之后时解析失败"
[ "$(status_value base_files)" = "2" ] || fail "初始 base_files 不是 2"
echo "PASS 初始扫描和查询"

printf 'gamma' > "$ROOT/new_gamma_report.txt"
if ! wait_for 3 query_has "new_gamma_report.txt" gamma; then
    fail "新文件没有通过增量层查到"
fi
echo "PASS 新建文件增量可见"

mv "$ROOT/new_gamma_report.txt" "$ROOT/renamed_omega.txt"
if ! wait_for 3 query_has "renamed_omega.txt" omega; then
    fail "改名后的文件没有查到"
fi
if ! wait_for 3 query_lacks "new_gamma_report.txt" gamma; then
    fail "改名后的旧名字仍然能查到"
fi
echo "PASS 文件改名"

rm "$ROOT/alpha_report.txt"
if ! wait_for 3 query_lacks "alpha_report.txt" alpha; then
    fail "删除的文件仍然能查到"
fi
echo "PASS 文件删除"

mkdir -p "$ROOT/newdir/nested"
sleep 0.2
printf 'deep' > "$ROOT/newdir/nested/deepdelta.txt"
if ! wait_for 3 query_has "deepdelta.txt" deepdelta; then
    fail "新目录里的文件没有查到"
fi
mv "$ROOT/newdir" "$ROOT/moveddir"
if ! wait_for 3 query_has "/moveddir/nested/deepdelta.txt" deepdelta; then
    fail "目录改名后的新路径没有查到"
fi
if ! wait_for 3 query_lacks "/newdir/" deepdelta; then
    fail "目录改名后的旧路径仍然存在"
fi
rm -rf "$ROOT/moveddir"
if ! wait_for 3 query_lacks "deepdelta.txt" deepdelta; then
    fail "目录删除后的文件仍然能查到"
fi
echo "PASS 目录新增、改名、删除"

if ! query_lacks "base-" kidx; then
    fail "索引数据目录被当成了用户文件"
fi
if ! query_lacks "base-" ksearchd; then
    fail "索引数据目录被当成了用户文件（2）"
fi
echo "PASS 数据目录排除"

"$CTL" --socket "$SOCK" reindex >/dev/null 2>&1 || fail "reindex 请求失败"
if ! wait_for 20 rebuild_finished; then
    fail "reindex 没有完成或覆盖层没有清空"
fi
[ "$(status_value reindex_count)" = "1" ] || fail "reindex_count 不是 1"
query_has "beta_report.txt" report || fail "reindex 后 beta_report 丢失"
query_has "renamed_omega.txt" omega || fail "reindex 后 omega 丢失"
query_lacks "alpha_report.txt" alpha || fail "reindex 后已删除文件又出现"
echo "PASS 手动重建并清理覆盖层"

"$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || fail "shutdown 请求失败"
if ! wait_for 5 bash -c "! kill -0 $PID 2>/dev/null"; then
    fail "守护进程没有退出"
fi
PID=""
echo "PASS 关闭"
echo "ALL PASS"
