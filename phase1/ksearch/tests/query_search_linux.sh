#!/usr/bin/env bash
# 查询语法、目录结果、Unicode 折叠和动态目录的端到端测试。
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

mkdir -p "$ROOT/sub" "$ROOT/报告文件夹"
printf 'x' > "$ROOT/报告.pdf"
printf 'x' > "$ROOT/报告草稿.txt"
printf 'x' > "$ROOT/sub/项目报告.docx"
printf 'x' > "$ROOT/notes.txt"
printf 'x' > "$ROOT/ÄPFEL.txt"
printf 'x' > "$ROOT/报告文件夹/inside.txt"
printf 'x' > "$ROOT/ＡＢＣ１２３.txt"
dd if=/dev/zero of="$ROOT/big.pdf" bs=1024 count=4 status=none

"$DAEMON" --root "$ROOT" --data-dir "$DATA" --socket "$SOCK" \
    --reconcile-interval-secs 0 --reindex-threshold 1000 >"$LOG" 2>&1 &
PID=$!
if ! wait_for 10 test -S "$SOCK"; then
    fail "守护进程 10 秒内没有创建 socket"
fi

search_has "报告文件夹" "type:dir 报告" || fail "目录结果缺失"
search_lacks "报告.pdf" "type:dir 报告" || fail "type:dir 混入了文件"
search_has "报告.pdf" "ext:pdf 报告" || fail "ext:pdf 过滤失败"
search_lacks "项目报告.docx" "ext:pdf 报告" || fail "ext:pdf 混入了 docx"
search_has "报告.pdf" "type:file 报告 !草稿" || fail "NOT 过滤失败"
search_lacks "报告草稿.txt" "type:file 报告 !草稿" || fail "NOT 没有排除草稿"
search_has "ÄPFEL.txt" "äpfel" || fail "Unicode 小写折叠失败"
search_has "big.pdf" "size:>1k ext:pdf" || fail "size 过滤失败"
search_lacks "notes.txt" "size:>1k ext:pdf" || fail "size 过滤没有排除小文件"
search_has "inside.txt" "path:报告文件夹" || fail "path 过滤失败"
search_has "ＡＢＣ１２３.txt" "abc123" || fail "NFKC 全角/半角匹配失败"

# 正则
regex_hits="$(search 'regex:"^报告.*\.pdf$" type:file' --limit 10)"
echo "$regex_hits" | grep -Fq "报告.pdf" || fail "正则查询没有命中 报告.pdf"
if echo "$regex_hits" | grep -Fq "项目报告.docx"; then
    fail "正则查询错误命中 docx"
fi

# 排序：big.pdf 是逻辑大小最大的文件，应排在第一个
first_sorted="$(search 'type:file sort:size order:desc' --limit 2 | head -n 1)"
echo "$first_sorted" | grep -Fq "big.pdf" || fail "sort:size order:desc 结果不对: $first_sorted"
echo "PASS 查询语法、过滤、正则、排序和 Unicode/NFKC"

# 动态新增目录 / 文件应出现在结果里（覆盖层目录）
mkdir -p "$ROOT/新目录"
printf 'x' > "$ROOT/新目录/新文件.txt"
if ! wait_for 3 search_has "新目录" "type:dir 新目录"; then
    fail "运行期间新增的目录没有被搜索到"
fi
if ! wait_for 3 search_has "新文件.txt" "新文件"; then
    fail "新目录里的文件没有被搜索到"
fi
rm -rf "$ROOT/新目录"
if ! wait_for 3 search_lacks "新目录" "type:dir 新目录"; then
    fail "删除后的目录仍然能搜到"
fi
if ! wait_for 3 search_lacks "新文件.txt" "新文件"; then
    fail "删除目录里的文件仍然能搜到"
fi
echo "PASS 动态目录结果"

if "$CTL" --socket "$SOCK" search '"未闭合' >/dev/null 2>&1; then
    fail "语法错误的查询不应成功"
fi
echo "PASS 语法错误返回失败"

"$CTL" --socket "$SOCK" shutdown >/dev/null 2>&1 || true
wait_for 5 bash -c "! kill -0 $PID 2>/dev/null" || true
PID=""
echo "ALL PASS"
