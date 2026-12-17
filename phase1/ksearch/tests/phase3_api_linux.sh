#!/usr/bin/env bash
# 阶段 3：自动化接口端到端测试。
# 覆盖：CLI JSON 契约、HTTP 回环接口与令牌、暂停/恢复/刷新、EFU 导入导出与持久化、
# 保存的搜索、roots 配置编辑。只在 mktemp -d 临时目录里操作。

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
ROOT_EXTRA="$TMP/root_extra"
DATA="$TMP/data"
SOCK="$TMP/daemon.sock"
LOG="$TMP/daemon.log"
SAVED="$TMP/saved.tsv"
TOKEN="test-token-2026"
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

search() {
    ctl search "$@" 2>/dev/null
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
    ctl status 2>/dev/null | awk -F= -v k="$1" '$1 == k { print $2; exit }'
}

start_daemon() {
    "$DAEMON" --root "$ROOT" --data-dir "$DATA" --socket "$SOCK" \
        --reconcile-interval-secs 0 --reindex-threshold 1000 \
        --http-bind 127.0.0.1:0 --http-token "$TOKEN" >>"$LOG" 2>&1 &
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

http_get() {
    # http_get <端口> <路径> [Bearer 令牌]  -> 输出保存到 $TMP/http.out，返回 HTTP 状态码
    local port="$1"
    local path="$2"
    local token="${3:-}"
    local out="$TMP/http.out"
    exec 3<>/dev/tcp/127.0.0.1/"$port" || return 1
    {
        printf 'GET %s HTTP/1.1\r\n' "$path"
        printf 'Host: 127.0.0.1\r\n'
        printf 'Connection: close\r\n'
        if [ -n "$token" ]; then
            printf 'Authorization: Bearer %s\r\n' "$token"
        fi
        printf '\r\n'
    } >&3
    cat <&3 >"$out"
    exec 3>&-
    head -n 1 "$out" | awk '{print $2}'
}

http_post() {
    local port="$1"
    local path="$2"
    local out="$TMP/http.out"
    exec 3<>/dev/tcp/127.0.0.1/"$port" || return 1
    {
        printf 'POST %s HTTP/1.1\r\n' "$path"
        printf 'Host: 127.0.0.1\r\n'
        printf 'Content-Length: 0\r\n'
        printf 'Connection: close\r\n\r\n'
    } >&3
    cat <&3 >"$out"
    exec 3>&-
    head -n 1 "$out" | awk '{print $2}'
}

mkdir -p "$ROOT/sub" "$ROOT_EXTRA" "$DATA"
printf 'x' > "$ROOT/报告.pdf"
printf 'x' > "$ROOT/notes.txt"
printf 'x' > "$ROOT/sub/本地报告.txt"
printf 'x' > "$ROOT_EXTRA/extra.txt"

# HTTP 非回环地址必须显式确认并提供令牌
if "$DAEMON" --root "$ROOT" --data-dir "$TMP/d1" --socket "$TMP/s1.sock" \
    --http-bind 0.0.0.0:0 >"$TMP/reject1.out" 2>&1; then
    fail "非回环 HTTP 未显式确认本应失败"
fi
grep -q -- "--http-allow-remote" "$TMP/reject1.out" || fail "非回环 HTTP 缺少 --http-allow-remote 提示"
if "$DAEMON" --root "$ROOT" --data-dir "$TMP/d2" --socket "$TMP/s2.sock" \
    --http-bind 0.0.0.0:0 --http-allow-remote >"$TMP/reject2.out" 2>&1; then
    fail "非回环 HTTP 没有令牌本应失败"
fi
grep -q "访问令牌" "$TMP/reject2.out" || fail "非回环 HTTP 缺少令牌要求提示"
echo "PASS HTTP 非回环绑定保护"

start_daemon

# 1. JSON 契约
json_search="$(ctl --json search 'type:file 报告' --limit 5)" || fail "JSON 搜索失败"
echo "$json_search" | grep -Fq '"schema_version":1' || fail "JSON 搜索缺少 schema_version: $json_search"
echo "$json_search" | grep -Fq '"command":"search"' || fail "JSON 搜索缺少 command"
echo "$json_search" | grep -Fq '"name":"报告.pdf"' || fail "JSON 搜索结果缺少 报告.pdf: $json_search"
echo "$json_search" | grep -Fq '"source":"base"' || fail "JSON 搜索结果缺少 source"

json_status="$(ctl --json status)" || fail "JSON status 失败"
echo "$json_status" | grep -Fq '"schema_version":1' || fail "JSON status 缺少 schema_version"
echo "$json_status" | grep -Fq '"roots":1' || fail "JSON status roots 不是 1"
echo "$json_status" | grep -Fq '"paused":false' || fail "JSON status paused 不是 false"
echo "$json_status" | grep -Fq '"http_enabled":true' || fail "JSON status 未显示 HTTP 开启"
echo "$json_status" | grep -Fq "\"root_details\":[{\"path\":\"$ROOT\"" || fail "JSON status 缺少 root_details"
if echo "$json_status" | grep -Fq "$TOKEN"; then
    fail "status 泄露了 HTTP 令牌"
fi

json_version="$(ctl --json version)" || fail "JSON version 失败"
echo "$json_version" | grep -Fq '"protocol":1' || fail "version 缺少 protocol: $json_version"
echo "$json_version" | grep -Fq '"schema":1' || fail "version 缺少 schema: $json_version"
echo "$json_version" | grep -Fq '"daemon_version"' || fail "version 缺少 daemon_version"

bad_json="$(ctl --json search '"未闭合' 2>/dev/null)"
bad_status=$?
if [ "$bad_status" -eq 0 ]; then
    fail "语法错误查询本应非零退出"
fi
echo "$bad_json" | grep -Fq '"ok":false' || fail "JSON 错误响应缺少 ok:false: $bad_json"
echo "$bad_json" | grep -Fq '"schema_version":1' || fail "JSON 错误响应缺少 schema_version"
echo "PASS CLI JSON 契约"

# 2. HTTP 接口（循环地址 + Bearer 令牌）
PORT="$(status_value http_bind | sed 's/.*://')"
[ -n "$PORT" ] || fail "status 没有 http_bind"

code="$(http_get "$PORT" '/v1/search?q=type%3Afile+%E6%8A%A5%E5%91%8A')"
[ "$code" = "401" ] || fail "HTTP 无令牌应返回 401，实际 $code"
grep -Fq 'WWW-Authenticate: Bearer' "$TMP/http.out" || fail "401 响应缺少 WWW-Authenticate"

code="$(http_get "$PORT" '/v1/search?q=report' 'wrong-token-0000')"
[ "$code" = "401" ] || fail "HTTP 错误令牌应返回 401，实际 $code"

code="$(http_get "$PORT" '/v1/search?q=type%3Afile+%E6%8A%A5%E5%91%8A&limit=5' "$TOKEN")"
[ "$code" = "200" ] || fail "HTTP 带令牌搜索应返回 200，实际 $code: $(cat "$TMP/http.out")"
grep -Fq '"schema_version":1' "$TMP/http.out" || fail "HTTP 搜索响应缺少 schema_version"
grep -Fq '"command":"search"' "$TMP/http.out" || fail "HTTP 搜索响应缺少 command"
grep -Fq '"name":"报告.pdf"' "$TMP/http.out" || fail "HTTP 搜索没有返回 报告.pdf"
if grep -Fq "HTTP/1.1 200" "$TMP/http.out" && ! grep -Fq "Content-Type: application/json" "$TMP/http.out"; then
    fail "HTTP 响应缺少 JSON Content-Type"
fi

code="$(http_get "$PORT" '/v1/status' "$TOKEN")"
[ "$code" = "200" ] || fail "HTTP status 应返回 200，实际 $code"
grep -Fq '"command":"status"' "$TMP/http.out" || fail "HTTP status 响应不对"

code="$(http_get "$PORT" '/v1/search?q=x&limit=abc' "$TOKEN")"
[ "$code" = "400" ] || fail "HTTP 非法 limit 应返回 400，实际 $code"
code="$(http_get "$PORT" '/v1/not-exist' "$TOKEN")"
[ "$code" = "404" ] || fail "HTTP 未知路径应返回 404，实际 $code"
code="$(http_post "$PORT" '/v1/search?q=x')"
[ "$code" = "405" ] || fail "HTTP POST 应返回 405，实际 $code"
if grep -Fq "$TOKEN" "$LOG"; then
    fail "daemon 日志泄露了 HTTP 令牌"
fi
echo "PASS HTTP 回环接口与令牌"

# 3. 暂停 / 恢复 / 刷新
ctl pause >/dev/null 2>&1 || fail "pause 失败"
[ "$(status_value paused)" = "true" ] || fail "pause 后 paused 不是 true"
printf 'y' > "$ROOT/while_paused.txt"
sleep 0.8
if search_has "while_paused.txt" while_paused; then
    fail "暂停期间新增文件不应可见"
fi
if ctl refresh >/dev/null 2>&1; then
    fail "暂停期间 refresh 本应失败"
fi
ctl resume >/dev/null 2>&1 || fail "resume 失败"
[ "$(status_value paused)" = "false" ] || fail "resume 后 paused 不是 false"
if ! wait_for 3 search_has "while_paused.txt" while_paused; then
    fail "恢复后队列中的新增文件没有出现"
fi

before="$(status_value reconcile_count)"
ctl refresh >/dev/null 2>&1 || fail "refresh 失败"
after="$before"
for _ in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
    after="$(status_value reconcile_count)"
    if [ "$after" -gt "$before" ] 2>/dev/null; then
        break
    fi
    sleep 0.1
done
[ "$after" -gt "$before" ] || fail "refresh 后 reconcile_count 没有增加（$before -> $after）"
echo "PASS 暂停、恢复与刷新"

# 4. EFU 导入 / 搜索 / 导出 / 持久化 / 卸载
cat > "$TMP/sample.efu" <<'EOF'
Filename,Size,Date Modified,Date Created,Attributes
"/virtual/导入报告.pdf",999,133485408000000000,133472160000000000,32
"/virtual/报告目录",0,0,0,16
"/virtual/说明, 文档.txt",12,2024/01/01 00:00:00,2024/01/01 00:00:00,32
EOF
import_out="$(ctl --json import-efu "$TMP/sample.efu" --name demo)" || fail "import-efu 失败"
echo "$import_out" | grep -Fq '"entries":3' || fail "import 条目数不对: $import_out"
echo "$import_out" | grep -Fq '"files":2' || fail "import 文件数不对: $import_out"
echo "$import_out" | grep -Fq '"dirs":1' || fail "import 目录数不对: $import_out"

lists_out="$(ctl --json lists)" || fail "lists 失败"
echo "$lists_out" | grep -Fq '"name":"demo"' || fail "lists 没有 demo: $lists_out"
echo "$lists_out" | grep -Fq '"entries":3' || fail "lists 条目数不对"

imported_search="$(ctl --json search 'type:file 导入报告')" || fail "导入列表搜索失败"
echo "$imported_search" | grep -Fq '"name":"导入报告.pdf"' || fail "导入文件搜不到"
echo "$imported_search" | grep -Fq '"source":"efu"' || fail "导入文件 source 不是 efu"
echo "$imported_search" | grep -Fq '"size":999' || fail "导入文件大小丢失"
echo "$imported_search" | grep -Fq '"path":"/virtual/导入报告.pdf"' || fail "导入文件路径丢失"

dir_search="$(ctl --json search 'type:dir 报告目录')" || fail "导入目录搜索失败"
echo "$dir_search" | grep -Fq '"name":"报告目录"' || fail "导入目录搜不到"
echo "$dir_search" | grep -Fq '"kind":"dir"' || fail "导入目录 kind 不对"
echo "$dir_search" | grep -Fq '"source":"efu"' || fail "导入目录 source 不对"

regex_search="$(ctl --json search 'regex:"^说明.*\.txt$"')" || fail "导入列表正则搜索失败"
echo "$regex_search" | grep -Fq '"name":"说明, 文档.txt"' || fail "带逗号的导入文件名搜不到"

export_out="$(ctl --json export-efu "$TMP/export.efu")" || fail "export-efu 失败"
echo "$export_out" | grep -Fq '"ok":true' || fail "export-efu JSON 不对"
head -n 1 "$TMP/export.efu" | grep -Fq 'Filename,Size,Date Modified,Date Created,Attributes' || fail "EFU 表头不对"
grep -Fq "\"$ROOT/报告.pdf\"" "$TMP/export.efu" || fail "导出缺少基础索引文件"
grep -Fq '"/virtual/导入报告.pdf",999,133485408000000000,133472160000000000,32' "$TMP/export.efu" \
    || fail "导出没有保留导入项的大小/时间/属性字段"
grep -Fq '"/virtual/报告目录",0,0,0,16' "$TMP/export.efu" || fail "导出没有保留导入目录属性"

cat > "$TMP/bad.efu" <<'EOF'
Size,Attributes
1,32
EOF
bad_import="$(ctl --json import-efu "$TMP/bad.efu" 2>/dev/null)"
bad_import_status=$?
[ "$bad_import_status" -ne 0 ] || fail "缺少 Filename 列的 EFU 本应导入失败"
echo "$bad_import" | grep -Fq '"ok":false' || fail "导入失败 JSON 缺少 ok:false"

# 重启后导入列表应持久化
stop_daemon
start_daemon
lists_after="$(ctl --json lists)" || fail "重启后 lists 失败"
echo "$lists_after" | grep -Fq '"name":"demo"' || fail "重启后导入列表丢失: $lists_after"
echo "$lists_after" | grep -Fq '"entries":3' || fail "重启后导入列表条目数不对"
[ -f "$DATA/lists/64656d6f.efu" ] || fail "导入列表缓存文件不存在"
search_has "导入报告.pdf" "type:file 导入报告" || fail "重启后导入文件搜不到"

ctl --json unimport-efu demo >/dev/null || fail "unimport-efu 失败"
[ ! -f "$DATA/lists/64656d6f.efu" ] || fail "卸载后缓存文件仍存在"
if ctl search "type:file 导入报告" 2>/dev/null | grep -Fq "导入报告.pdf"; then
    fail "卸载后导入文件仍能搜到"
fi
echo "PASS EFU 导入导出、持久化与卸载"

# 5. 保存的搜索（CLI 与界面共享文件格式）
saved_add="$( "$CTL" --saved-file "$SAVED" --json saved add 报告 "ext:pdf 报告" )" || fail "saved add 失败"
echo "$saved_add" | grep -Fq '"command":"saved-add"' || fail "saved add JSON 不对"
saved_list="$( "$CTL" --saved-file "$SAVED" --json saved list )" || fail "saved list 失败"
echo "$saved_list" | grep -Fq '"name":"报告"' || fail "saved list 缺少名称"
echo "$saved_list" | grep -Fq '"query":"ext:pdf 报告"' || fail "saved list 缺少查询"
head -n 1 "$SAVED" | grep -Fq 'KSSAVED 1' || fail "保存文件头不对"
saved_run="$( "$CTL" --socket "$SOCK" --saved-file "$SAVED" --json saved run 报告 --limit 5 )" || fail "saved run 失败"
echo "$saved_run" | grep -Fq '"command":"saved-run"' || fail "saved run command 不对"
echo "$saved_run" | grep -Fq '"saved":"报告"' || fail "saved run 缺少 saved 字段"
echo "$saved_run" | grep -Fq '"name":"报告.pdf"' || fail "saved run 结果不对"
"$CTL" --saved-file "$SAVED" --json saved remove 报告 >/dev/null || fail "saved remove 失败"
saved_empty="$( "$CTL" --saved-file "$SAVED" --json saved list )" || fail "saved list 第二次失败"
echo "$saved_empty" | grep -Fq '"count":0' || fail "saved remove 后列表不为空"
echo "PASS 保存的搜索"

# 6. roots 配置编辑与生效
CONF="$TMP/roots.ini"
cat > "$CONF" <<EOF
[general]
data_dir = $DATA
socket = $SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000

[root]
path = $ROOT
EOF
roots_add="$( "$CTL" --json roots add "$ROOT_EXTRA" --config "$CONF" )" || fail "roots add 失败"
echo "$roots_add" | grep -Fq "$ROOT_EXTRA" || fail "roots add JSON 缺少新根: $roots_add"
grep -Fq "$ROOT_EXTRA" "$CONF" || fail "配置文件没有写入新根"
"$CTL" --json roots add "$ROOT_EXTRA" --config "$CONF" >/dev/null 2>&1
dup_status=$?
[ "$dup_status" -ne 0 ] || fail "重复添加根目录本应失败"
roots_rm="$( "$CTL" --json roots remove "$ROOT_EXTRA" --config "$CONF" )" || fail "roots remove 失败"
echo "$roots_rm" | grep -Fq "$ROOT_EXTRA" && fail "roots remove JSON 仍包含已移除目录"
if grep -Fq "$ROOT_EXTRA" "$CONF"; then
    fail "配置文件仍保留已移除目录"
fi
"$CTL" --json roots remove "$ROOT" --config "$CONF" >/dev/null 2>&1
last_status=$?
[ "$last_status" -ne 0 ] || fail "删除最后一个根目录本应失败"

roots_list="$(ctl --json roots list)" || fail "roots list 失败"
echo "$roots_list" | grep -Fq "\"path\":\"$ROOT\"" || fail "roots list 缺少当前根: $roots_list"

# 用编辑后的配置启动另一个守护进程，验证新增根目录会进入索引
"$CTL" --json roots add "$ROOT_EXTRA" --config "$CONF" >/dev/null || fail "roots add 第二次失败"
stop_daemon
CONF_DATA="$TMP/data_conf"
CONF_SOCK="$TMP/conf.sock"
cat > "$CONF" <<EOF
[general]
data_dir = $CONF_DATA
socket = $CONF_SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000

[root]
path = $ROOT

[root]
path = $ROOT_EXTRA
EOF
"$DAEMON" --config "$CONF" >"$TMP/conf-daemon.log" 2>&1 &
PID=$!
if ! wait_for 15 test -S "$CONF_SOCK"; then
    fail "配置守护进程 15 秒内没有创建 socket: $(cat "$TMP/conf-daemon.log" 2>/dev/null)"
fi
[ "$("$CTL" --socket "$CONF_SOCK" status 2>/dev/null | awk -F= '$1=="roots"{print $2}')" = "2" ] \
    || fail "编辑后的配置没有两个根目录"
if ! "$CTL" --socket "$CONF_SOCK" search extra 2>/dev/null | grep -Fq "extra.txt"; then
    fail "配置里新增根目录的文件搜不到"
fi
echo "PASS roots 目录管理"

"$CTL" --socket "$CONF_SOCK" shutdown >/dev/null 2>&1 || fail "配置守护进程 shutdown 失败"
if ! wait_for 10 bash -c "! kill -0 $PID 2>/dev/null"; then
    fail "配置守护进程没有退出"
fi
PID=""
echo "ALL PASS"
