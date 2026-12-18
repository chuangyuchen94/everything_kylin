#!/usr/bin/env bash
# 验证引导安装脚本 setup.sh 的复制/校验逻辑（--no-launch，不启动界面）。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
SETUP="$BIN_DIR/setup.sh"

if [ ! -f "$SETUP" ]; then
    echo "找不到引导脚本: $SETUP" >&2
    exit 2
fi
for required in ksearchgui ksearchd ksearchctl scripts/install_app_entry.sh icons/kylin-search.svg; do
    if [ ! -e "$BIN_DIR/$required" ]; then
        echo "测试布局缺少文件: $BIN_DIR/$required" >&2
        exit 2
    fi
done

TMP="$(mktemp -d)" || exit 2
trap 'rm -rf -- "$TMP"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

HOME_DIR="$TMP/home"
TARGET="$TMP/My Apps/kylin-search"
mkdir -p "$HOME_DIR" "$TMP/My Apps"

# 1. --help
bash "$SETUP" --help >/dev/null 2>&1 || fail "setup.sh --help 失败"

# 2. 复制到含空格的目标目录（不启动界面）
output="$(HOME="$HOME_DIR" XDG_CONFIG_HOME="$TMP/xdg-config" XDG_DATA_HOME="$TMP/xdg-data" \
    bash "$SETUP" --target "$TARGET" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "setup.sh 复制失败 (exit $status): $output"
for file in ksearchgui ksearchd ksearchctl scripts/install_app_entry.sh icons/kylin-search.svg; do
    [ -e "$TARGET/$file" ] || fail "安装目标缺少 $file"
done
[ -x "$TARGET/ksearchgui" ] || fail "ksearchgui 不可执行"
[ -x "$TARGET/ksearchd" ] || fail "ksearchd 不可执行"
[ -x "$TARGET/ksearchctl" ] || fail "ksearchctl 不可执行"
[ -x "$TARGET/scripts/install_app_entry.sh" ] || fail "install_app_entry.sh 不可执行"
echo "$output" | grep -Fq "$TARGET" || fail "输出没有显示安装路径: $output"
echo "PASS setup.sh 复制到用户目录"

# 3. 重复执行应可覆盖/幂等
output="$(HOME="$HOME_DIR" XDG_CONFIG_HOME="$TMP/xdg-config" XDG_DATA_HOME="$TMP/xdg-data" \
    bash "$SETUP" --target "$TARGET" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "setup.sh 重复执行失败 (exit $status): $output"
[ -x "$TARGET/ksearchgui" ] || fail "重复执行后 ksearchgui 不可执行"
echo "PASS setup.sh 重复执行"

# 4. 源目录定位：在安装目录内再次运行 setup.sh 不应复制到自己内部
output="$(HOME="$HOME_DIR" XDG_CONFIG_HOME="$TMP/xdg-config" XDG_DATA_HOME="$TMP/xdg-data" \
    bash "$TARGET/setup.sh" --target "$TARGET" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "在安装目录内运行 setup.sh 失败 (exit $status): $output"
[ -x "$TARGET/ksearchgui" ] || fail "安装目录内运行后 ksearchgui 不可执行"
echo "PASS setup.sh 在安装目录内运行"

# 5. 非图形会话启动应友好报错（不实际打开界面）
if HOME="$HOME_DIR" XDG_CONFIG_HOME="$TMP/xdg-config" XDG_DATA_HOME="$TMP/xdg-data" \
    DISPLAY= WAYLAND_DISPLAY= bash "$SETUP" --target "$TARGET" >"$TMP/nodisplay.out" 2>&1; then
    fail "无图形会话时本应失败"
fi
grep -Fq "未检测到图形会话" "$TMP/nodisplay.out" || fail "无图形会话错误提示不明确: $(cat "$TMP/nodisplay.out")"
echo "PASS setup.sh 无图形会话提示"

echo "ALL PASS"
