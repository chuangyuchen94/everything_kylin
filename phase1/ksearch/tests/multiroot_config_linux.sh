#!/usr/bin/env bash
# 多根目录 + 配置文件端到端测试。
# 覆盖：--config 加载、多根聚合查询、相对/绝对 exclude、增量更新、
# 重启复用多根快照、配置变化导致快照不匹配并重建。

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
ROOT_A="$TMP/root_a"
ROOT_B="$TMP/root_b"
DATA="$TMP/data"
SOCK="$TMP/daemon.sock"
CONF="$TMP/ksearch.ini"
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

search() {
    "$CTL" --socket "$SOCK" search "$@" 2>/dev/null
}

search_has() {
    local needle="$1"
    shift
    search "$@" | grep -Fq -- "$needle"
}

search_lacks() {
    local needle="$1"
    shift
    if search "$@" | grep -Fq -- "$needle"; then
        return 1
    fi
    return 0
}

status_value() {
    "$CTL" --socket "$SOCK" status 2>/dev/null | awk -F= -v k="$1" '$1 == k { print $2; exit }'
}

start_daemon() {
    "$DAEMON" --config "$CONF" >>"$LOG" 2>&1 &
    PID=$!
    if ! wait_for 15 test -S "$SOCK"; then
        fail "守护进程 15 秒内没有创建 socket"
    fi
}

stop_daemon() {
    "$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || fail "shutdown 请求失败"
    if ! wait_for 10 bash -c "! kill -0 $PID 2>/dev/null"; then
        fail "守护进程没有退出"
    fi
    PID=""
}

mkdir -p "$ROOT_A/.cache" "$ROOT_A/private" "$ROOT_B/.cache" "$ROOT_B/sub" "$DATA"
printf 'a' > "$ROOT_A/a1_alpha.txt"
printf 'x' > "$ROOT_A/.cache/cache_a.txt"
printf 'x' > "$ROOT_A/private/secret_a.txt"
printf 'b' > "$ROOT_B/b2_beta.txt"
printf 'b' > "$ROOT_B/sub/b3_gamma.txt"
printf 'x' > "$ROOT_B/.cache/cache_b.txt"

cat > "$CONF" <<EOF
# multi-root test config
[general]
data_dir = $DATA
socket = $SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000
exclude = .cache
exclude = private

[root]
path = $ROOT_A

[root]
path = $ROOT_B
EOF

# 1. 首次启动：按配置构建两个根
start_daemon
grep -q "no reusable snapshot; building initial index for 2 root(s)" "$LOG" || fail "首次启动没有按两个根构建"
[ "$(status_value roots)" = "2" ] || fail "status roots 不是 2"
[ "$(status_value base_files)" = "3" ] || fail "多根 base_files 不是 3（应为 1 + 2）"
[ "$(status_value generation)" = "1" ] || fail "首次 generation 不是 1"
search_has "a1_alpha.txt" a1_alpha || fail "根 A 的文件搜不到"
search_has "b2_beta.txt" b2_beta || fail "根 B 的文件搜不到"
search_has "b3_gamma.txt" b3_gamma || fail "根 B 子目录文件搜不到"
search_lacks "cache_a.txt" cache || fail "相对 exclude=.cache 在根 A 没有生效"
search_lacks "cache_b.txt" cache || fail "相对 exclude=.cache 在根 B 没有生效"
search_lacks "secret_a.txt" secret || fail "相对 exclude=private 没有生效"
echo "PASS 多根初始构建、查询和排除规则"

# 2. 运行期间在第二个根里新增文件，覆盖层应生效
printf 'n' > "$ROOT_B/new_delta.txt"
if ! wait_for 3 search_has "new_delta.txt" new_delta; then
    fail "第二个根里新增的文件没有通过增量层查到"
fi
if ! wait_for 3 search_lacks "new_delta.txt" "type:dir new_delta"; then
    fail "type:dir 不应返回文件"
fi
echo "PASS 第二个根的增量更新"

# 3. 重启复用多根快照
stop_daemon
[ -f "$DATA/snapshot-1.meta" ] || fail "缺少 snapshot-1.meta"
ls "$DATA"/dirs-1-0.state "$DATA"/dirs-1-1.state >/dev/null 2>&1 || fail "缺少多根目录状态文件"
start_daemon
grep -q "reusing snapshot generation=1 roots=2" "$LOG" || fail "重启没有复用两棵根的快照"
[ "$(status_value generation)" = "1" ] || fail "复用后 generation 不是 1"
[ "$(status_value base_files)" = "3" ] || fail "复用后 base_files 不是 3"
search_has "new_delta.txt" new_delta || fail "复用快照 + 启动对账后增量文件丢失"
search_has "a1_alpha.txt" a1_alpha || fail "复用后根 A 文件丢失"
echo "PASS 多根快照复用"

# 4. 配置变化（去掉根 B）后不复用旧快照，重新构建
stop_daemon
cat > "$CONF" <<EOF
[general]
data_dir = $DATA
socket = $SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000
exclude = .cache
exclude = private

[root]
path = $ROOT_A
EOF
start_daemon
grep -q "no reusable snapshot; building initial index for 1 root(s)" "$LOG" || fail "根配置变化后没有重建快照"
[ "$(status_value roots)" = "1" ] || fail "配置变更后 roots 不是 1"
[ "$(status_value base_files)" = "1" ] || fail "配置变更后 base_files 不是 1"
search_has "a1_alpha.txt" a1_alpha || fail "配置变更后根 A 文件缺失"
search_lacks "b2_beta.txt" b2_beta || fail "配置变更后根 B 文件仍出现"
echo "PASS 配置变化触发快照重建"

# 5. --config 与 --root 不能同时使用
if "$DAEMON" --config "$CONF" --root "$ROOT_A" >/dev/null 2>&1; then
    fail "--config 与 --root 同时使用本应报错"
fi
echo "PASS 参数互斥检查"

stop_daemon
echo "ALL PASS"
