#!/usr/bin/env bash
# 阶段 5 故障演练：诊断输出、内容索引重置、损坏内容索引恢复、损坏快照重建、
# kill -9 后快照复用 + 启动对账。只在 mktemp -d 临时目录里操作。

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
CONTENT="$ROOT/docs"
DATA="$TMP/data"
SOCK="$TMP/daemon.sock"
CONF="$TMP/fault.ini"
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

ctl() {
    "$CTL" --socket "$SOCK" "$@"
}

search_has() {
    local needle="$1"
    shift
    ctl search "$@" 2>/dev/null | grep -Fq -- "$needle"
}

content_status_value() {
    ctl content-status 2>/dev/null | awk -F= -v k="$1" '$1 == k { print $2; exit }'
}

wait_content_scan() {
    local target="$1"
    local seconds="${2:-20}"
    local attempts=$((seconds * 10))
    local i=0
    while [ "$i" -lt "$attempts" ]; do
        local scanning count
        scanning="$(content_status_value content_scanning)"
        count="$(content_status_value content_scan_count)"
        if [ "$scanning" = "false" ] && [ -n "$count" ] && [ "$count" -ge "$target" ] 2>/dev/null; then
            return 0
        fi
        sleep 0.1
        i=$((i + 1))
    done
    return 1
}

start_daemon() {
    "$DAEMON" --config "$CONF" >>"$LOG" 2>&1 &
    PID=$!
    if ! wait_for 15 "$CTL" --socket "$SOCK" ping; then
        fail "守护进程 15 秒内没有就绪"
    fi
}

stop_daemon() {
    ctl shutdown >/dev/null 2>&1 || fail "shutdown 请求失败"
    if ! wait_for 10 bash -c "! kill -0 $PID 2>/dev/null"; then
        fail "守护进程没有退出"
    fi
    PID=""
}

mkdir -p "$CONTENT" "$DATA"
printf 'filename only secretname_file\n' > "$ROOT/secretname_file.txt"
printf '预算 内容测试 基础文档\n' > "$CONTENT/note.txt"

cat > "$CONF" <<EOF
[general]
data_dir = $DATA
socket = $SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000

[content]
enabled = true
dir = $CONTENT
parse_timeout_secs = 5
scan_interval_secs = 0
types = txt

[root]
path = $ROOT
EOF

start_daemon
if ! wait_content_scan 1 20; then
    fail "首次内容扫描没有完成"
fi
[ "$(content_status_value content_indexed)" = "1" ] || fail "首次内容索引数量不对"
search_has "secretname_file.txt" secretname || fail "基础文件名搜索失败"
ctl --json content 预算 2>/dev/null | grep -Fq '"name":"note.txt"' || fail "基础内容搜索失败"

# 1. doctor 诊断摘要（不泄露根目录/文件名）
doctor_text="$(ctl doctor)" || fail "doctor 失败"
echo "$doctor_text" | grep -Fq '守护进程: 可达' || fail "doctor 未显示守护进程状态"
echo "$doctor_text" | grep -Fq '文件名索引:' || fail "doctor 未显示索引摘要"
echo "$doctor_text" | grep -Fq '内容搜索: 开启' || fail "doctor 未显示内容搜索状态"
if echo "$doctor_text" | grep -Fq "$ROOT"; then
    fail "doctor 文本泄露了根目录路径"
fi
if echo "$doctor_text" | grep -Fq "secretname_file"; then
    fail "doctor 文本泄露了文件名"
fi
doctor_json="$(ctl --json doctor)" || fail "doctor --json 失败"
echo "$doctor_json" | grep -Fq '"command":"doctor"' || fail "doctor JSON command 不对"
echo "$doctor_json" | grep -Fq '"daemon_ok":true' || fail "doctor JSON daemon_ok 不对"
echo "$doctor_json" | grep -Fq '"content_enabled":true' || fail "doctor JSON 缺少内容状态"
echo "$doctor_json" | grep -Fq '"content_indexed":1' || fail "doctor JSON 内容数量不对"
echo "$doctor_json" | grep -Fq '"warnings":[' || fail "doctor JSON 缺少 warnings"
if echo "$doctor_json" | grep -Fq "$ROOT" || echo "$doctor_json" | grep -Fq "secretname_file"; then
    fail "doctor JSON 泄露了路径或文件名"
fi
echo "PASS doctor 诊断摘要与隐私保护"

# 2. 内容索引重置并自动重扫
before="$(content_status_value content_scan_count)"
ctl content-reset >/dev/null || fail "content-reset 失败"
if ! wait_content_scan $((before + 1)) 20; then
    fail "content-reset 后没有完成重扫"
fi
ctl --json content 预算 2>/dev/null | grep -Fq '"name":"note.txt"' || fail "content-reset 后内容不可搜"
[ "$(content_status_value content_indexed)" = "1" ] || fail "content-reset 后索引数量不对"
echo "PASS 内容索引重置与重扫"

# 3. 损坏内容索引：启动时记录并重建
stop_daemon
printf 'this is not a valid content index' > "$DATA/content/index.bin"
: > "$LOG"
start_daemon
if ! wait_content_scan 1 20; then
    fail "损坏内容索引后没有重建扫描"
fi
grep -q "无法加载内容索引" "$LOG" || fail "损坏内容索引没有日志提示"
ctl --json content 预算 2>/dev/null | grep -Fq '"name":"note.txt"' || fail "内容索引重建后内容不可搜"
[ "$(content_status_value content_indexed)" = "1" ] || fail "内容索引重建后数量不对"
echo "PASS 损坏内容索引恢复"

# 4. 损坏基础快照：回退全量重建，内容索引保持可用
stop_daemon
[ -f "$DATA/base-1.kidx" ] || fail "缺少基础快照文件"
printf 'corrupted snapshot bytes' > "$DATA/base-1.kidx"
: > "$LOG"
start_daemon
if ! wait_content_scan 1 20; then
    fail "快照损坏重建后内容扫描没有完成"
fi
grep -q "no reusable snapshot; building initial index" "$LOG" || fail "损坏快照没有触发全量重建"
search_has "secretname_file.txt" secretname || fail "快照重建后文件名搜索失败"
ctl --json content 预算 2>/dev/null | grep -Fq '"name":"note.txt"' || fail "快照重建后内容搜索失败"
echo "PASS 损坏基础快照回退重建"

# 5. kill -9 后重启：快照复用 + 启动对账 + 内容初始扫描补齐停机期间变化
printf 'before kill marker\n' > "$ROOT/before_kill.txt"
if ! wait_for 3 search_has "before_kill.txt" "before_kill"; then
    fail "kill 前新增文件没有进入索引"
fi
kill -9 "$PID" 2>/dev/null || true
wait "$PID" 2>/dev/null || true
PID=""
printf 'missed while dead deadfilemark\n' > "$ROOT/missed_while_dead.txt"
printf 'missed content 预算 deadcontentmark\n' > "$CONTENT/missed_content.txt"
: > "$LOG"
start_daemon
if ! wait_for 5 search_has "missed_while_dead.txt" missed_while_dead; then
    fail "kill -9 重启后启动对账没有补齐文件名索引"
fi
search_has "before_kill.txt" "before_kill" || fail "kill -9 重启后旧文件丢失"
if ! wait_content_scan 1 20; then
    fail "kill -9 重启后内容初始扫描没有完成"
fi
if ! wait_for 5 bash -c "$CTL --socket '$SOCK' --json content deadcontentmark 2>/dev/null | grep -Fq missed_content.txt"; then
    fail "kill -9 重启后内容索引没有补齐停机期间的新增文件"
fi
grep -q "reusing snapshot" "$LOG" || fail "kill -9 重启后没有复用快照"
echo "PASS kill -9 后快照复用、启动对账与内容补齐"

stop_daemon
echo "ALL PASS"
