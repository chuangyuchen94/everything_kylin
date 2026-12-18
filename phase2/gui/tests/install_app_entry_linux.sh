#!/usr/bin/env bash
# 验证应用菜单 .desktop 入口/图标安装脚本（只写临时 HOME/XDG_DATA_HOME）。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
GUI="$BIN_DIR/ksearchgui"
INSTALLER="$BIN_DIR/scripts/install_app_entry.sh"
ICON_SRC="$BIN_DIR/icons/kylin-search.svg"

if [ ! -x "$GUI" ]; then
    echo "找不到可执行文件: $GUI" >&2
    exit 2
fi
if [ ! -f "$INSTALLER" ]; then
    echo "找不到安装脚本: $INSTALLER" >&2
    exit 2
fi
if [ ! -f "$ICON_SRC" ]; then
    echo "找不到图标: $ICON_SRC" >&2
    exit 2
fi

TMP="$(mktemp -d)" || exit 2
trap 'rm -rf -- "$TMP"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

HOME_DIR="$TMP/home"
XDG_DATA="$TMP/xdg-data"
mkdir -p "$HOME_DIR" "$XDG_DATA"

# 1. 正常安装
out="$(HOME="$HOME_DIR" XDG_DATA_HOME="$XDG_DATA" bash "$INSTALLER" --app-dir "$BIN_DIR" 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "安装脚本失败 (exit $status): $out"
DESKTOP="$XDG_DATA/applications/kylin-search.desktop"
ICON="$XDG_DATA/icons/hicolor/scalable/apps/kylin-search.svg"
[ -f "$DESKTOP" ] || fail "没有生成 $DESKTOP"
[ -f "$ICON" ] || fail "没有安装图标 $ICON"
[ -s "$ICON" ] || fail "安装的图标为空"
grep -Fq '[Desktop Entry]' "$DESKTOP" || fail "desktop 缺少 [Desktop Entry]"
grep -Fq 'Type=Application' "$DESKTOP" || fail "desktop 缺少 Type=Application"
grep -Fq 'Terminal=false' "$DESKTOP" || fail "desktop 缺少 Terminal=false"
grep -Fq 'Name[zh_CN]=麒麟文件搜索' "$DESKTOP" || fail "desktop 缺少中文名称"
grep -Fq "Exec=\"$GUI\"" "$DESKTOP" || fail "desktop 的 Exec 不是绝对路径: $(cat "$DESKTOP")"
grep -Fq "Icon=$ICON" "$DESKTOP" || fail "desktop 的 Icon 路径不对"
if [ -f "$XDG_DATA/applications/kylin-search.desktop.tmp" ]; then
    fail "残留临时 desktop 文件"
fi
echo "PASS 应用菜单入口和图标安装"

# 2. 卸载
out="$(HOME="$HOME_DIR" XDG_DATA_HOME="$XDG_DATA" bash "$INSTALLER" --uninstall 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "卸载脚本失败 (exit $status): $out"
[ ! -f "$DESKTOP" ] || fail "卸载后 desktop 文件仍在"
[ ! -f "$ICON" ] || fail "卸载后图标仍在"
echo "PASS 应用菜单入口和图标卸载"

# 3. 程序目录含空格时的 Exec 引号
SPACE_APP="$TMP/app dir"
mkdir -p "$SPACE_APP"
cp "$GUI" "$SPACE_APP/ksearchgui"
chmod +x "$SPACE_APP/ksearchgui"
touch "$SPACE_APP/kylin-search.svg"
out="$(HOME="$HOME_DIR" XDG_DATA_HOME="$XDG_DATA" bash "$INSTALLER" --app-dir "$SPACE_APP" 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "含空格目录安装失败 (exit $status): $out"
grep -Fq "Exec=\"$SPACE_APP/ksearchgui\"" "$DESKTOP" || fail "含空格路径的 Exec 没有正确加引号: $(cat "$DESKTOP")"
echo "PASS 含空格程序目录的 desktop Exec 引号"

# 4. 找不到程序时返回失败
if HOME="$HOME_DIR" XDG_DATA_HOME="$XDG_DATA" bash "$INSTALLER" --app-dir "$TMP/missing" >/dev/null 2>&1; then
    fail "不存在的程序目录本应失败"
fi
echo "PASS 非法程序目录检查"

echo "ALL PASS"
