#!/usr/bin/env bash
# 阶段 4：内容搜索端到端测试。
# 覆盖：内容目录扫描、TXT/GB18030/UTF-16/HTML/OOXML/ODF/PDF 解析、中文二元组与拉丁词短语、
# 内容过滤 content:、内容检索接口、持久化与增量、worker 崩溃/超时隔离、配额与跳过原因、关闭时零占用。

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

content_status() {
    ctl content-status 2>/dev/null
}

content_status_value() {
    content_status | awk -F= -v k="$1" '$1 == k { print $2; exit }'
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
    "$DAEMON" --config "$CONF" --http-bind 127.0.0.1:0 >>"$LOG" 2>&1 &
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
    local port="$1"
    local path="$2"
    local out="$TMP/http.out"
    exec 3<>/dev/tcp/127.0.0.1/"$port" || return 1
    {
        printf 'GET %s HTTP/1.1\r\n' "$path"
        printf 'Host: 127.0.0.1\r\n'
        printf 'Connection: close\r\n\r\n'
    } >&3
    cat <&3 >"$out"
    exec 3>&-
    head -n 1 "$out" | awk '{print $2}'
}

mkdir -p "$CONTENT" "$DATA"
printf '年度预算报告 项目计划 annual report 2026\n' > "$CONTENT/notes.txt"
printf 'Annual Report 2026\nProject Plan\n' > "$CONTENT/english.txt"
printf 'annual budget report keeps words apart\n' > "$CONTENT/separated.txt"
cat > "$CONTENT/page.html" <<'HTML'
<html><head><title>T</title><style>.x{color:red}</style><script>hiddenbad()</script></head><body><p>Hello &amp; world 项目计划</p><div>预算报告</div></body></html>
HTML
base64 -d > "$CONTENT/gb.txt" <<'B64'
ufqx6rHgwuuy4srUCsTqtsjUpMvjsai45go=
B64
base64 -d > "$CONTENT/utf16.txt" <<'B64'
//5VAFQARgAxADYAIAAWfwF4hVG5WyAAeZjudqGLElI=
B64
base64 -d > "$CONTENT/sample.docx" <<'B64'
UEsDBBQAAAAIAH1qkl3qpRaoYgAAAGkAAAATAAAAW0NvbnRlbnRfVHlwZXNdLnhtbB3MwQ3DIAwAwFUi/sGkjz4qQpbIAgi5SVVsI2xVdPsqvQEuboPq9MGuL+HVLT64LcX921CnQZV1dadZewBoOZGyemnIg+pTOmVTL/2Alss7Hwi3EO5QhA3ZZrsOlyL8s/QDUEsDBBQAAAAIAH1qkl3hP5mtwwAAAPIAAAARAAAAd29yZC9kb2N1bWVudC54bWxVjr1uwjAUhV/F8k5uyBChKD8bc4byAMFxQ5B9b2S7JN07sXXqXqmMTF3gfdKKt0COQIjlO9LVp3NuWgxasZ00tiXM+DwIOZMoqG6xyfjqZTlb8CJP+6Qm8aYlOjZohTbpM75xrksArNhIXdmAOomDVq9kdOVsQKaBnkzdGRLS2hYbrSAKwxh01SL3lWuq3312HsbD5ePpdzwfLt8f/8evv/3P+LlPwd89J+XmsdLQVgrHSlUhi8IofvJgaoX7Bjz+z69QSwECFAAUAAAACAB9apJd6qUWqGIAAABpAAAAEwAAAAAAAAAAAAAAgAEAAAAAW0NvbnRlbnRfVHlwZXNdLnhtbFBLAQIUABQAAAAIAH1qkl3hP5mtwwAAAPIAAAARAAAAAAAAAAAAAACAAZMAAAB3b3JkL2RvY3VtZW50LnhtbFBLBQYAAAAAAgACAIAAAACFAQAAAAA=
B64
base64 -d > "$CONTENT/sample.xlsx" <<'B64'
UEsDBBQAAAAIAH1qkl1XTarOTQAAAFoAAAAUAAAAeGwvc2hhcmVkU3RyaW5ncy54bWyzsa/IzVEoSy0qzszPs1Uy1DNQsrezKS4usbMpzrSzKbF7unbx013Lnk3Z9rR1qY1+iZ2NPkgcIueYl1eamKMQlFqWmleaipDVB+kHAFBLAwQUAAAACAB9apJdCLmb9UsAAABhAAAAGAAAAHhsL3dvcmtzaGVldHMvc2hlZXQxLnhtbLOxr8jNUShLLSrOzM+zVTLUM1Cyt7Mpzy/KLs5ITS2xswFTLokliXY2RfnldjbJdjZldoZGxiamNvpldjb6yXY2+mAJfSSV+ggDAFBLAQIUABQAAAAIAH1qkl1XTarOTQAAAFoAAAAUAAAAAAAAAAAAAACAAQAAAAB4bC9zaGFyZWRTdHJpbmdzLnhtbFBLAQIUABQAAAAIAH1qkl0IuZv1SwAAAGEAAAAYAAAAAAAAAAAAAACAAX8AAAB4bC93b3Jrc2hlZXRzL3NoZWV0MS54bWxQSwUGAAAAAAIAAgCIAAAAAAEAAAAA
B64
base64 -d > "$CONTENT/sample.pptx" <<'B64'
UEsDBBQAAAAIAH1qkl19JwVJgwAAANIAAAAVAAAAcHB0L3NsaWRlcy9zbGlkZTEueG1ss7GvyM1RKEstKs7Mz7NVMtQzULK3symwKs5JAVHJwRC6uCCkKDUVwgKRJRVO+SmVdjaJVgUgoghElNg92zPl+ZJdz6a1P1+xX+HZgvaXi2bY6IMkQGQRmAQrR9YTUJRanJpXkliSmZ+n4JKanI1Fhz7CQn2IC8AUxEn6MFeCxHJS7ABQSwECFAAUAAAACAB9apJdfScFSYMAAADSAAAAFQAAAAAAAAAAAAAAgAEAAAAAcHB0L3NsaWRlcy9zbGlkZTEueG1sUEsFBgAAAAABAAEAQwAAALYAAAAAAA==
B64
base64 -d > "$CONTENT/sample.odt" <<'B64'
UEsDBBQAAAAIAH1qkl0pHXdlggAAAMgAAAALAAAAY29udGVudC54bWyzsa/IzVEoSy0qzszPs1Uy1DNQsrezyU9Ly0xOtUrJTy7NTc0r0U3OzytJzStRqMjNySu2gsjaKuUrQQVKUitKbJVKlOAak/JTKuEckKydDYi0KrB7uqfh2ZR9z6a1P1u4WOHlwp3PZ697sW7h045JNvpQFTb6KPpgPIiRMB66y+wAUEsBAhQAFAAAAAgAfWqSXSkdd2WCAAAAyAAAAAsAAAAAAAAAAAAAAIABAAAAAGNvbnRlbnQueG1sUEsFBgAAAAABAAEAOQAAAKsAAAAAAA==
B64
base64 -d > "$CONTENT/sample.ods" <<'B64'
UEsDBBQAAAAIAH1qkl1tWmN7fwAAANMAAAALAAAAY29udGVudC54bWyzsa/IzVEoSy0qzszPs1Uy1DNQsrezyU9Ly0xOtUrJTy7NTc0r0U3OzytJzSuBSyTlp1TCOcUFRamJKcUZqakldjYliUk5qVZgUjc5NSfHzqYktaLEqsDuxcIVzxbsebmo5fm66QpGBkZmNvpQGRt9TE362MyGCUJsh/EwHAkAUEsBAhQAFAAAAAgAfWqSXW1aY3t/AAAA0wAAAAsAAAAAAAAAAAAAAIABAAAAAGNvbnRlbnQueG1sUEsFBgAAAAABAAEAOQAAAKgAAAAAAA==
B64
base64 -d > "$CONTENT/sample.odp" <<'B64'
UEsDBBQAAAAIAH1qkl1MMp5ZfwAAAMkAAAALAAAAY29udGVudC54bWyzsa/IzVEoSy0qzszPs1Uy1DNQsrezyU9Ly0xOtUrJTy7NTc0r0U3OzytJzSuBSyTlp1TCOQVFqcWpeSWJJZn5eXY2KUWJ5VYFiempdjYlqRUlVgV2z/ZMeb5kl8LTPQ3Ppux7Nq392cLFNvpQORt9JPX6WA2EiULshPEwnAYAUEsBAhQAFAAAAAgAfWqSXUwynll/AAAAyQAAAAsAAAAAAAAAAAAAAIABAAAAAGNvbnRlbnQueG1sUEsFBgAAAAABAAEAOQAAAKgAAAAAAA==
B64
base64 -d > "$CONTENT/sample.pdf" <<'B64'
JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA0MDAgMjAwXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA2MyA+PgpzdHJlYW0KQlQgL0YxIDE4IFRmIDIwIDEwMCBUZCAoQW5udWFsIFJlcG9ydCAyMDI2IFByb2plY3QgUGxhbikgVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMSAvQmFzZUZvbnQgL0hlbHZldGljYSA+PgplbmRvYmoKeHJlZgowIDYKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzNTMgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA2IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgo0MjMKJSVFT0YK
B64
base64 -d > "$CONTENT/sample_cn.pdf" <<'B64'
JVBERi0xLjQKMSAwIG9iago8PCAvVHlwZSAvQ2F0YWxvZyAvUGFnZXMgMiAwIFIgPj4KZW5kb2JqCjIgMCBvYmoKPDwgL1R5cGUgL1BhZ2VzIC9LaWRzIFszIDAgUl0gL0NvdW50IDEgPj4KZW5kb2JqCjMgMCBvYmoKPDwgL1R5cGUgL1BhZ2UgL1BhcmVudCAyIDAgUiAvTWVkaWFCb3ggWzAgMCA0MDAgMjAwXSAvQ29udGVudHMgNCAwIFIgL1Jlc291cmNlcyA8PCAvRm9udCA8PCAvRjEgNSAwIFIgPj4gPj4gPj4KZW5kb2JqCjQgMCBvYmoKPDwgL0xlbmd0aCA0OCA+PgpzdHJlYW0KQlQgL0YxIDIwIFRmIDIwIDEwMCBUZCA8MDAwMTAwMDIwMDAzMDAwND4gVGogRVQKZW5kc3RyZWFtCmVuZG9iago1IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9UeXBlMCAvQmFzZUZvbnQgL1Rlc3RDSksgL0VuY29kaW5nIC9JZGVudGl0eS1IIC9EZXNjZW5kYW50Rm9udHMgWzYgMCBSXSAvVG9Vbmljb2RlIDcgMCBSID4+CmVuZG9iago2IDAgb2JqCjw8IC9UeXBlIC9Gb250IC9TdWJ0eXBlIC9DSURGb250VHlwZTIgL0Jhc2VGb250IC9UZXN0Q0pLIC9DSURTeXN0ZW1JbmZvIDw8IC9SZWdpc3RyeSAoQWRvYmUpIC9PcmRlcmluZyAoSWRlbnRpdHkpIC9TdXBwbGVtZW50IDAgPj4gL0ZvbnREZXNjcmlwdG9yIDggMCBSIC9EVyAxMDAwID4+CmVuZG9iago3IDAgb2JqCjw8IC9MZW5ndGggMzgwID4+CnN0cmVhbQovQ0lESW5pdCAvUHJvY1NldCBmaW5kcmVzb3VyY2UgYmVnaW4KMTIgZGljdCBiZWdpbgpiZWdpbmNtYXAKL0NJRFN5c3RlbUluZm8gPDwgL1JlZ2lzdHJ5IChBZG9iZSkgL09yZGVyaW5nIChVQ1MpIC9TdXBwbGVtZW50IDAgPj4gZGVmCi9DTWFwTmFtZSAvQWRvYmUtSWRlbnRpdHktVUNTIGRlZgovQ01hcFR5cGUgMiBkZWYKMSBiZWdpbmNvZGVzcGFjZXJhbmdlCjwwMDAwPiA8RkZGRj4KZW5kY29kZXNwYWNlcmFuZ2UKNCBiZWdpbmJmY2hhcgo8MDAwMT4gPDk4ODQ+CjwwMDAyPiA8N0I5Nz4KPDAwMDM+IDw2MkE1Pgo8MDAwND4gPDU0NEE+CmVuZGJmY2hhcgplbmRjbWFwCkNNYXBOYW1lIGN1cnJlbnRkaWN0IC9DTWFwIGRlZmluZXJlc291cmNlIHBvcAplbmQKZW5kCmVuZHN0cmVhbQplbmRvYmoKOCAwIG9iago8PCAvVHlwZSAvRm9udERlc2NyaXB0b3IgL0ZvbnROYW1lIC9UZXN0Q0pLIC9GbGFncyA0IC9Gb250QkJveCBbMCAtMjAwIDEwMDAgODAwXSAvSXRhbGljQW5nbGUgMCAvQXNjZW50IDgwMCAvRGVzY2VudCAtMjAwIC9DYXBIZWlnaHQgNzAwIC9TdGVtViA4MCA+PgplbmRvYmoKeHJlZgowIDkKMDAwMDAwMDAwMCA2NTUzNSBmIAowMDAwMDAwMDA5IDAwMDAwIG4gCjAwMDAwMDAwNTggMDAwMDAgbiAKMDAwMDAwMDExNSAwMDAwMCBuIAowMDAwMDAwMjQxIDAwMDAwIG4gCjAwMDAwMDAzMzggMDAwMDAgbiAKMDAwMDAwMDQ3MCAwMDAwMCBuIAowMDAwMDAwNjUwIDAwMDAwIG4gCjAwMDAwMDEwODAgMDAwMDAgbiAKdHJhaWxlcgo8PCAvU2l6ZSA5IC9Sb290IDEgMCBSID4+CnN0YXJ0eHJlZgoxMjQ1CiUlRU9GCg==
B64
printf 'rankword once
' > "$CONTENT/rank1.txt"
printf 'rankword rankword rankword 更多匹配
' > "$CONTENT/rank2.txt"
printf 'legacy 旧版文档 预算 legacycontent' > "$CONTENT/legacy.doc"
printf 'not a pdf' > "$CONTENT/bad.pdf"
{ printf 'largecontent 预算 '; head -c 100000 /dev/zero | tr '\0' 'a'; } > "$CONTENT/big.txt"

cat > "$CONF" <<EOF
[general]
data_dir = $DATA
socket = $SOCK
reconcile_interval_secs = 0
reindex_threshold = 1000

[content]
enabled = true
dir = $CONTENT
max_file_size = 65536
max_index_bytes = 2097152
parse_timeout_secs = 5
scan_interval_secs = 0
worker_memory_mb = 128
types = txt,md,html,htm,docx,xlsx,pptx,odt,ods,odp,pdf

[root]
path = $ROOT
EOF

start_daemon
if ! wait_content_scan 1 20; then
    fail "首次内容扫描没有完成"
fi

# 1. 覆盖范围与解析结果
status_json="$(ctl --json content-status)" || fail "content-status --json 失败"
echo "$status_json" | grep -Fq '"content_enabled":true' || fail "content-status 未启用: $status_json"
echo "$status_json" | grep -Fq "\"content_dirs\":[\"$CONTENT\"]" || fail "content-status 缺少目录: $status_json"
echo "$status_json" | grep -Fq '"content_indexed":16' || fail "已索引文档数不是 16: $status_json"
echo "$status_json" | grep -Fq '"content_errors":1' || fail "解析失败数不是 1: $status_json"
echo "$status_json" | grep -Fq '"content_skipped":1' || fail "跳过数不是 1: $status_json"
echo "$status_json" | grep -Fq '"content_unsupported_types":"doc,xls,ppt,docm,xlsm,pptm,wps,et,dps"' || fail "未支持类型列表不对"
echo "$status_json" | grep -Fq 'bad.pdf' || fail "缺少 bad.pdf 错误记录"
echo "$status_json" | grep -Fq 'PDF 解析失败' || fail "缺少 PDF 解析失败原因"
echo "$status_json" | grep -Fq 'big.txt' || fail "缺少 big.txt 跳过记录"
echo "$status_json" | grep -Fq '超过上限' || fail "缺少大小超限原因"
content_status | grep -Fq "content_dir[0].path=$CONTENT" || fail "文本 content-status 缺少目录"
echo "PASS 内容覆盖范围、解析错误与跳过记录"

# 2. 内容检索接口：中文二元组、拉丁词短语、各格式样例
hits="$(ctl --json content 预算)" || fail "content 预算 失败"
for name in notes.txt gb.txt page.html sample.docx sample.ods sample_cn.pdf; do
    echo "$hits" | grep -Fq "\"name\":\"$name\"" || fail "内容搜索 预算 缺少 $name: $hits"
done
for name in legacy.doc big.txt bad.pdf; do
    if echo "$hits" | grep -Fq "\"name\":\"$name\""; then
        fail "内容搜索 预算 不应命中 $name"
    fi
done
echo "$hits" | grep -Fq '"snippet":' || fail "内容搜索缺少 snippet"
echo "$hits" | grep -Fq '年度预算报告' || fail "snippet 中没有匹配上下文"

phrase="$(ctl --json content 年度预算报告)" || fail "中文短语搜索失败"
echo "$phrase" | grep -Fq '"count":3' || fail "年度预算报告 命中数不是 3: $phrase"
echo "$phrase" | grep -Fq '"name":"notes.txt"' || fail "年度预算报告 缺少 notes.txt"
echo "$phrase" | grep -Fq '"name":"sample.docx"' || fail "年度预算报告 缺少 sample.docx"
if echo "$phrase" | grep -Fq 'sample_cn.pdf'; then
    fail "短语 年度预算报告 不应命中缺少 年度 的 sample_cn.pdf"
fi

english="$(ctl --json content 'annual report')" || fail "英文短语搜索失败"
echo "$english" | grep -Fq '"count":3' || fail "annual report 命中数不是 3: $english"
echo "$english" | grep -Fq '"name":"english.txt"' || fail "annual report 缺少 english.txt"
echo "$english" | grep -Fq '"name":"sample.pdf"' || fail "annual report 缺少 sample.pdf"
if echo "$english" | grep -Fq 'separated.txt'; then
    fail "短语 annual report 不应命中词序不连续的 separated.txt"
fi
separated="$(ctl --json content 'annual budget')" || fail "annual budget 搜索失败"
echo "$separated" | grep -Fq '"count":1' || fail "annual budget 命中数不是 1: $separated"
echo "$separated" | grep -Fq '"name":"separated.txt"' || fail "annual budget 缺少 separated.txt"

project="$(ctl --json content 项目计划)" || fail "项目计划 搜索失败"
echo "$project" | grep -Fq '"count":4' || fail "项目计划 命中数不是 4: $project"
for name in notes.txt page.html utf16.txt sample.odt; do
    echo "$project" | grep -Fq "\"name\":\"$name\"" || fail "项目计划 缺少 $name"
done
if echo "$project" | grep -Fq 'hiddenbad'; then
    fail "HTML script 内容不应进入索引"
fi

ctl --json content 国标编码测试 | grep -Fq '"name":"gb.txt"' || fail "GB18030 文件搜不到"
ctl --json content utf16 | grep -Fq '"name":"utf16.txt"' || fail "UTF-16 文件搜不到"
ctl --json content 季度收入 | grep -Fq '"name":"sample.xlsx"' || fail "XLSX 内容搜不到"
ctl --json content 表格预算 | grep -Fq '"name":"sample.ods"' || fail "ODS 内容搜不到"
ctl --json content 'presentation deck' | grep -Fq '"name":"sample.pptx"' || fail "PPTX 内容搜不到"
ctl --json content 开放文档 | grep -Fq '"name":"sample.odt"' || fail "ODT 内容搜不到"
ctl --json content 开放文档 | grep -Fq '"name":"sample.odp"' || fail "ODP 内容搜不到"
ctl --json content 'project plan' | grep -Fq '"name":"sample.pdf"' || fail "PDF 内容搜不到"
ctl --json content hiddenbad | grep -Fq '"count":0' || fail "HTML script 内容被错误索引"
ctl --json content legacycontent | grep -Fq '"count":0' || fail "旧版 .doc 被错误索引"
ctl --json content largecontent | grep -Fq '"count":0' || fail "超限文件被错误索引"
ranked="$(ctl --json content rankword)" || fail "相关性测试查询失败"
case "$ranked" in
    *'"name":"rank2.txt"'*'"name":"rank1.txt"'*) ;;
    *) fail "内容相关性排序不正确（rank2 应排在 rank1 前）: $ranked" ;;
esac
echo "$ranked" | grep -Fq '"score":' || fail "内容 JSON 缺少 score 字段"
echo "PASS 内容检索：中文/英文、TXT/GB18030/UTF-16/HTML/OOXML/ODF/PDF"

# 2b. 事件驱动增量：scan_interval_secs=0 时不手动 reindex 也应很快入库
before_auto="$(content_status_value content_scan_count)"
printf 'autoeventmark 项目计划 事件增量
' > "$CONTENT/auto_new.txt"
AUTO_OK=0
for _ in $(seq 1 60); do
    if ctl --json content autoeventmark 2>/dev/null | grep -Fq '"name":"auto_new.txt"'; then
        AUTO_OK=1
        break
    fi
    sleep 0.1
done
[ "$AUTO_OK" = "1" ] || fail "文件保存后事件驱动的增量内容扫描没有生效"
if ! wait_content_scan $((before_auto + 1)) 10; then
    fail "事件驱动内容扫描计数没有增加"
fi
[ "$(content_status_value content_indexed)" = "17" ] || fail "事件增量后 content_indexed 不是 17"
echo "PASS 事件驱动内容增量"

# 3. 主搜索语法 content: 与 HTTP 接口
search_has "notes.txt" "content:预算 ext:txt" || fail "search content:预算 ext:txt 缺少 notes.txt"
search_has "gb.txt" "content:预算 ext:txt" || fail "search content:预算 ext:txt 缺少 gb.txt"
search_lacks "sample.docx" "content:预算 ext:txt" || fail "ext:txt 过滤没有排除 docx"
search_has "sample.odt" "content:项目计划 ext:odt" || fail "content + ext:odt 搜索失败"
search_lacks "notes.txt" "content:项目计划 ext:odt" || fail "content + ext:odt 过滤没有排除 txt"
search_has "sample.pdf" 'content:"annual report" type:file' || fail "内容短语与 type:file 组合失败"
search_lacks "separated.txt" 'content:"annual report" type:file' || fail "内容短语错误命中 separated.txt"

PORT="$(ctl status 2>/dev/null | awk -F= '$1 == "http_bind" { print $2; exit }' | sed 's/.*://')"
[ -n "$PORT" ] || fail "status 没有 http_bind"
code="$(http_get "$PORT" '/v1/content?q=%E9%A2%84%E7%AE%97&limit=10')"
[ "$code" = "200" ] || fail "HTTP /v1/content 应返回 200，实际 $code"
grep -Fq '"command":"content"' "$TMP/http.out" || fail "HTTP /v1/content 响应不对"
grep -Fq '"name":"notes.txt"' "$TMP/http.out" || fail "HTTP /v1/content 缺少 notes.txt"
grep -Fq '"snippet":' "$TMP/http.out" || fail "HTTP /v1/content 缺少 snippet"
code="$(http_get "$PORT" '/v1/content/status')"
[ "$code" = "200" ] || fail "HTTP /v1/content/status 应返回 200，实际 $code"
grep -Fq '"command":"content-status"' "$TMP/http.out" || fail "HTTP content-status 响应不对"
echo "PASS 主搜索 content: 过滤与 HTTP 内容接口"

# 4. 持久化、增量与删除
[ -f "$DATA/content/index.bin" ] || fail "缺少内容索引持久化文件"
stop_daemon
start_daemon
if ! wait_content_scan 1 20; then
    fail "重启后内容扫描没有完成"
fi
[ "$(content_status_value content_indexed)" = "17" ] || fail "重启后 content_indexed 不是 17"
[ "$(content_status_value content_errors)" = "1" ] || fail "重启后 content_errors 不是 1"
[ "$(content_status_value content_skipped)" = "1" ] || fail "重启后 content_skipped 不是 1"
ctl --json content 预算 | grep -Fq '"name":"notes.txt"' || fail "重启后内容索引不可用"

rm -f "$CONTENT/english.txt"
printf '年度预算报告 项目计划 annual report 2026 persistmark 新追加\n' > "$CONTENT/notes.txt"
before="$(content_status_value content_scan_count)"
ctl content-reindex >/dev/null || fail "content-reindex 失败"
if ! wait_content_scan $((before + 1)) 20; then
    fail "增量内容扫描没有完成"
fi
ctl --json content persistmark | grep -Fq '"name":"notes.txt"' || fail "修改后的内容没有重新索引"
if ctl --json content 'annual report' | grep -Fq '"name":"english.txt"'; then
    fail "删除的文件仍能内容搜索到"
fi
[ "$(content_status_value content_indexed)" = "16" ] || fail "删除后 content_indexed 不是 16"
[ "$(content_status_value content_errors)" = "1" ] || fail "未变化的错误文件被重试或丢失"
[ "$(content_status_value content_skipped)" = "1" ] || fail "未变化的跳过文件状态不对"

printf '新文档 内容测试 项目计划\n' > "$CONTENT/newdoc.txt"
before="$(content_status_value content_scan_count)"
ctl content-reindex >/dev/null || fail "第二次 content-reindex 失败"
if ! wait_content_scan $((before + 1)) 20; then
    fail "新增文件内容扫描没有完成"
fi
ctl --json content 新文档 | grep -Fq '"name":"newdoc.txt"' || fail "新增文件内容搜不到"
echo "PASS 内容索引持久化、增量更新与删除"

# 5. worker 崩溃隔离
children="$(cat /proc/$PID/task/*/children 2>/dev/null | tr ' ' '\n' | grep -E '^[0-9]+$' | sort -u)"
[ -n "$children" ] || fail "没有找到内容解析 worker 子进程"
for child in $children; do
    kill -9 "$child" 2>/dev/null || true
done
sleep 0.2
kill -0 "$PID" 2>/dev/null || fail "worker 被杀后守护进程退出"
ctl ping >/dev/null 2>&1 || fail "worker 被杀后守护进程不可用"
printf 'crash one markerone\n' > "$CONTENT/crash1.txt"
printf 'crash two markertwo\n' > "$CONTENT/crash2.txt"
before="$(content_status_value content_scan_count)"
ctl content-reindex >/dev/null || fail "崩溃后 content-reindex 失败"
if ! wait_content_scan $((before + 1)) 20; then
    fail "崩溃后内容扫描没有完成"
fi
kill -0 "$PID" 2>/dev/null || fail "崩溃后二次扫描导致守护进程退出"
ctl --json content markertwo | grep -Fq '"name":"crash2.txt"' || fail "worker 崩溃后没有恢复解析新文件"
echo "PASS worker 崩溃隔离与自动恢复"

stop_daemon

# 6. 关闭内容搜索时零额外占用
NO_ROOT="$TMP/noroot"
NO_DATA="$TMP/nodata"
NO_SOCK="$TMP/no.sock"
NO_CONF="$TMP/no.ini"
mkdir -p "$NO_ROOT" "$NO_DATA"
printf '预算 content\n' > "$NO_ROOT/a.txt"
cat > "$NO_CONF" <<EOF
[general]
data_dir = $NO_DATA
socket = $NO_SOCK
reconcile_interval_secs = 0

[root]
path = $NO_ROOT
EOF
"$DAEMON" --config "$NO_CONF" >>"$LOG" 2>&1 &
PID=$!
if ! wait_for 15 "$CTL" --socket "$NO_SOCK" ping; then
    fail "未启用内容的守护进程没有就绪"
fi
"$CTL" --socket "$NO_SOCK" content-status 2>/dev/null | grep -Fq 'content_enabled=false' \
    || fail "未启用内容时 content_enabled 不是 false"
[ ! -e "$NO_DATA/content" ] || fail "关闭内容搜索时仍创建了内容索引目录"
if "$CTL" --socket "$NO_SOCK" content 预算 >/dev/null 2>&1; then
    fail "未启用内容时 content 命令本应失败"
fi
"$CTL" --socket "$NO_SOCK" shutdown >/dev/null 2>&1 || true
wait "$PID" 2>/dev/null || true
PID=""
echo "PASS 关闭内容搜索时零额外占用"

# 7. worker 超时隔离
TO_ROOT="$TMP/toroot"
TO_DATA="$TMP/todata"
TO_SOCK="$TMP/to.sock"
TO_CONF="$TMP/to.ini"
mkdir -p "$TO_ROOT/docs" "$TO_DATA"
printf 'slowcontent 预算\n' > "$TO_ROOT/docs/slow.txt"
cat > "$TO_CONF" <<EOF
[general]
data_dir = $TO_DATA
socket = $TO_SOCK
reconcile_interval_secs = 0

[content]
enabled = true
dir = $TO_ROOT/docs
parse_timeout_secs = 1
scan_interval_secs = 0
types = txt

[root]
path = $TO_ROOT
EOF
KSEARCH_CONTENT_WORKER_DELAY_MS=3000 "$DAEMON" --config "$TO_CONF" >>"$LOG" 2>&1 &
PID=$!
if ! wait_for 15 "$CTL" --socket "$TO_SOCK" ping; then
    fail "超时测试守护进程没有就绪"
fi
TO_OK=0
for _ in $(seq 1 100); do
    sc="$("$CTL" --socket "$TO_SOCK" content-status 2>/dev/null | awk -F= '$1=="content_scan_count"{print $2; exit}')"
    if [ -n "$sc" ] && [ "$sc" -ge 1 ] 2>/dev/null; then
        TO_OK=1
        break
    fi
    sleep 0.1
done
[ "$TO_OK" = "1" ] || fail "超时场景内容扫描没有结束"
"$CTL" --socket "$TO_SOCK" content-status 2>/dev/null | grep -Fq 'content_errors=1' || fail "超时没有记录解析失败"
"$CTL" --socket "$TO_SOCK" content-status 2>/dev/null | grep -Fq '内容解析超时' || fail "超时原因未记录"
kill -0 "$PID" 2>/dev/null || fail "解析超时后守护进程退出"
[ "$("$CTL" --socket "$TO_SOCK" ping 2>/dev/null)" = "PONG" ] || fail "解析超时后守护进程不可用"
"$CTL" --socket "$TO_SOCK" shutdown >/dev/null 2>&1 || true
wait "$PID" 2>/dev/null || true
PID=""
echo "PASS worker 超时隔离"

# 8. 配额限制与跳过原因
Q_ROOT="$TMP/qroot"
Q_DATA="$TMP/qdata"
Q_SOCK="$TMP/q.sock"
Q_CONF="$TMP/q.ini"
mkdir -p "$Q_ROOT/docs" "$Q_DATA"
head -c 2000 /dev/zero | tr '\0' 'q' > "$Q_ROOT/docs/quota.txt"
cat > "$Q_CONF" <<EOF
[general]
data_dir = $Q_DATA
socket = $Q_SOCK
reconcile_interval_secs = 0

[content]
enabled = true
dir = $Q_ROOT/docs
max_index_bytes = 200
parse_timeout_secs = 5
scan_interval_secs = 0
types = txt

[root]
path = $Q_ROOT
EOF
"$DAEMON" --config "$Q_CONF" >>"$LOG" 2>&1 &
PID=$!
if ! wait_for 15 "$CTL" --socket "$Q_SOCK" ping; then
    fail "配额测试守护进程没有就绪"
fi
Q_OK=0
for _ in $(seq 1 100); do
    sc="$("$CTL" --socket "$Q_SOCK" content-status 2>/dev/null | awk -F= '$1=="content_scan_count"{print $2; exit}')"
    if [ -n "$sc" ] && [ "$sc" -ge 1 ] 2>/dev/null; then
        Q_OK=1
        break
    fi
    sleep 0.1
done
[ "$Q_OK" = "1" ] || fail "配额场景内容扫描没有结束"
Q_STATUS="$("$CTL" --socket "$Q_SOCK" content-status 2>/dev/null)"
echo "$Q_STATUS" | grep -Fq 'content_indexed=0' || fail "超过配额的文件不应被索引: $Q_STATUS"
echo "$Q_STATUS" | grep -Fq 'content_skipped=1' || fail "超过配额没有记为跳过: $Q_STATUS"
echo "$Q_STATUS" | grep -Fq '超出内容索引配额' || fail "缺少配额跳过原因: $Q_STATUS"
"$CTL" --socket "$Q_SOCK" shutdown >/dev/null 2>&1 || true
wait "$PID" 2>/dev/null || true
PID=""
echo "PASS 配额限制与跳过原因"

echo "ALL PASS"
