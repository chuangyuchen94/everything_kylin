#!/usr/bin/env bash
# 阶段 6（第二梯队）端到端测试：并行 worker 配置、内容查询扩展（单字/通配符/正则/近邻）、
# 单文件重试、内容配置热重载（dir 变更生效、root 变更拒绝）。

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
CONTENT2="$ROOT/docs2"
DATA="$TMP/data"
SOCK="$TMP/daemon.sock"
CONF="$TMP/content.ini"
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

mkdir -p "$CONTENT" "$CONTENT2" "$DATA"
printf '年度预算报告 项目计划 annual report\n' > "$CONTENT/a.txt"
printf '报告草稿 预算 年度说明\n' > "$CONTENT/b.txt"
printf '预算 中间很多无关词语 报告\n' > "$CONTENT/c.txt"
printf 'not a pdf' > "$CONTENT/retry.pdf"
printf '热重载测试 reloadmark 内容\n' > "$CONTENT2/second.txt"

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
types = txt,pdf
workers = 2
worker_nice = 10
throttle_ms = 0

[root]
path = $ROOT
EOF

"$DAEMON" --config "$CONF" >>"$LOG" 2>&1 &
PID=$!
if ! wait_for 15 "$CTL" --socket "$SOCK" ping; then
    fail "守护进程没有就绪"
fi
if ! wait_content_scan 1 20; then
    fail "首次内容扫描没有完成"
fi
[ "$(content_status_value content_workers)" = "2" ] || fail "content_workers 不是 2"
[ "$(content_status_value content_indexed)" = "3" ] || fail "初始索引数量不是 3"
[ "$(content_status_value content_errors)" = "1" ] || fail "初始解析失败数量不是 1"
echo "PASS 并行 worker 配置与初始扫描"

# 单字中文走单字索引；通配符；正则；近邻
single="$(ctl --json content 报)" || fail "单字中文查询失败"
echo "$single" | grep -Fq '"count":3' || fail "单字查询 '报' 命中数不是 3: $single"
wild="$(ctl --json content 'rep*')" || fail "通配符查询失败"
echo "$wild" | grep -Fq '"name":"a.txt"' || fail "通配符 rep* 没有命中 a.txt"
if echo "$wild" | grep -Fq '"name":"b.txt"'; then
    fail "通配符 rep* 不应命中 b.txt"
fi
regex="$(ctl --json content 're:预算.{0,2}报告')" || fail "正则查询失败"
echo "$regex" | grep -Fq '"name":"a.txt"' || fail "正则查询没有命中 a.txt"
if echo "$regex" | grep -Fq '"name":"c.txt"'; then
    fail "正则查询错误命中 c.txt"
fi
prox="$(ctl --json content '"预算 报告"~2')" || fail "近邻查询失败"
echo "$prox" | grep -Fq '"name":"a.txt"' || fail "近邻查询没有命中 a.txt"
if echo "$prox" | grep -Fq '"name":"c.txt"'; then
    fail "近邻查询错误命中 c.txt"
fi
exact="$(ctl --json content '"预算 报告"' 2>/dev/null)" || fail "精确短语查询失败"
echo "$exact" | grep -Fq '"count":0' || fail "精确短语不应命中（a 中间隔了词）: $exact"
echo "PASS 内容查询：单字索引、通配符、正则、近邻"

# 单文件重试：修复 bad pdf 后无需重扫全部内容
base64 -d > "$CONTENT/retry.pdf" <<'B64'
JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA0MDAgMjAwXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA2MyA+PgpzdHJlYW0KQlQgL0YxIDE4IFRmIDIwIDEwMCBUZCAoQW5udWFsIFJlcG9ydCAyMDI2IFByb2plY3QgUGxhbikgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNTMgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MjMKJSVFT0YK
B64
ctl content-retry "$CONTENT/retry.pdf" >/dev/null || fail "content-retry 命令失败"
RETRY_OK=0
for _ in $(seq 1 100); do
    if ctl --json content 'annual report' 2>/dev/null | grep -Fq '"name":"retry.pdf"'; then
        RETRY_OK=1
        break
    fi
    sleep 0.1
done
[ "$RETRY_OK" = "1" ] || fail "content-retry 后 retry.pdf 没有重新入库"
[ "$(content_status_value content_errors)" = "0" ] || fail "重试成功后 content_errors 不是 0"
echo "PASS 单文件内容重试"

# 热重载：增加内容目录，无需重启；根目录变化应拒绝
awk -v target="dir = $CONTENT" -v extra="dir = $CONTENT2" '{ print } $0 == target { print extra }' "$CONF" > "$TMP/content.new.ini" && mv "$TMP/content.new.ini" "$CONF"
grep -Fq "dir = $CONTENT2" "$CONF" || fail "测试配置没有写入第二个内容目录"
ctl reload >/dev/null 2>&1 || fail "reload 命令失败"
RELOAD_OK=0
for _ in $(seq 1 100); do
    if ctl --json content reloadmark 2>/dev/null | grep -Fq '"name":"second.txt"'; then
        RELOAD_OK=1
        break
    fi
    sleep 0.1
done
[ "$RELOAD_OK" = "1" ] || fail "热重载后新内容目录没有生效"
[ "$(content_status_value content_dir_count)" = "2" ] || fail "热重载后 content_dir_count 不是 2"
ctl --json content 预算 2>/dev/null | grep -Fq '"name":"a.txt"' || fail "热重载后原有内容丢失"
echo "PASS 内容配置热重载"

cp "$CONF" "$TMP/content.bak.ini"
sed -i "s|^path = $ROOT$|path = $CONTENT2|" "$CONF"
if out="$(ctl reload 2>&1)"; then
    fail "根目录变化时 reload 本应失败"
fi
echo "$out" | grep -Fq "根目录变化需要重启守护进程" || fail "根目录变化拒绝信息不明确: $out"
cp "$TMP/content.bak.ini" "$CONF"
ctl --json content 预算 2>/dev/null | grep -Fq '"name":"a.txt"' || fail "reload 失败后原服务不可用"
echo "PASS 根目录变化拒绝热重载"

ctl shutdown >/dev/null 2>&1 || true
wait "$PID" 2>/dev/null || true
PID=""
echo "ALL PASS"
