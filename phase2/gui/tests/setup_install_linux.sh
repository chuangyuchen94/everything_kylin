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
for required in ksearchgui ksearchd ksearchctl VERSION scripts/install_app_entry.sh icons/kylin-search.svg; do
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

# 6. 已有安装：自动从应用菜单入口检测目标、备份旧版本并原地升级
PKG_VERSION="$(tr -d '[:space:]' < "$BIN_DIR/VERSION")"
mkdir -p "$TMP/xdg-config/kylin-search" "$TMP/xdg-data/applications"
printf '[general]

[root]
path = %s
' "$HOME_DIR" > "$TMP/xdg-config/kylin-search/config.ini"
cat > "$TMP/xdg-data/applications/kylin-search.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Kylin File Search
Exec="$TARGET/ksearchgui"
Icon=$TMP/xdg-data/icons/hicolor/scalable/apps/kylin-search.svg
Terminal=false
EOF
printf '0.0.1
' > "$TARGET/VERSION"
rm -rf -- "$TARGET.bak"
output="$(HOME="$HOME_DIR" XDG_CONFIG_HOME="$TMP/xdg-config" XDG_DATA_HOME="$TMP/xdg-data"     bash "$SETUP" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "自动检测升级失败 (exit $status): $output"
echo "$output" | grep -Fq "已升级" || fail "升级输出没有提示已升级: $output"
echo "$output" | grep -Fq "0.0.1 -> $PKG_VERSION" || fail "升级输出缺少版本变更: $output"
[ "$(tr -d '[:space:]' < "$TARGET/VERSION")" = "$PKG_VERSION" ] || fail "升级后目标版本不是 $PKG_VERSION"
[ -x "$TARGET/ksearchgui" ] || fail "升级后 ksearchgui 不可执行"
[ -x "$TARGET.bak/ksearchgui" ] || fail "升级没有保留旧版本备份"
[ "$(tr -d '[:space:]' < "$TARGET.bak/VERSION")" = "0.0.1" ] || fail "备份中的旧版本号不对"
echo "PASS setup.sh 自动检测已有安装并升级"

# 7. 回滚到升级前版本
output="$(HOME="$HOME_DIR" XDG_CONFIG_HOME="$TMP/xdg-config" XDG_DATA_HOME="$TMP/xdg-data"     bash "$SETUP" --rollback --no-launch --target "$TARGET" 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "回滚失败 (exit $status): $output"
echo "$output" | grep -Fq "已回滚" || fail "回滚输出不对: $output"
[ "$(tr -d '[:space:]' < "$TARGET/VERSION")" = "0.0.1" ] || fail "回滚后版本不是 0.0.1"
[ -x "$TARGET/ksearchgui" ] || fail "回滚后 ksearchgui 不可执行"
[ "$(tr -d '[:space:]' < "$TARGET.bak/VERSION")" = "$PKG_VERSION" ] || fail "回滚后备份目录不是升级前的新版本"
echo "PASS setup.sh 回滚到旧版本"

echo "ALL PASS"
