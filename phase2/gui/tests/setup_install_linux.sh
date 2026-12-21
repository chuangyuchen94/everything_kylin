#!/usr/bin/env bash
# 验证用户级安装脚本 install.sh 的安装/升级/回滚/状态/卸载逻辑，
# 以及 setup.sh 兼容包装和图形安装启动器（--no-launch，不启动界面）。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
BIN_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
INSTALL="$BIN_DIR/install.sh"
SETUP="$BIN_DIR/setup.sh"
LAUNCHER="$BIN_DIR/安装麒麟文件搜索.desktop"

if [ ! -f "$INSTALL" ]; then
    echo "找不到安装脚本: $INSTALL" >&2
    exit 2
fi
if [ ! -f "$SETUP" ]; then
    echo "找不到兼容脚本: $SETUP" >&2
    exit 2
fi
for required in ksearchgui ksearchd ksearchctl VERSION scripts/install_app_entry.sh icons/kylin-search.svg; do
    if [ ! -e "$BIN_DIR/$required" ]; then
        echo "测试布局缺少文件: $BIN_DIR/$required" >&2
        exit 2
    fi
done
if [ ! -f "$LAUNCHER" ]; then
    echo "测试布局缺少图形安装入口: $LAUNCHER" >&2
    exit 2
fi

TMP="$(mktemp -d)" || exit 2
trap 'rm -rf -- "$TMP"' EXIT

PKG_VERSION="$(tr -d '[:space:]' < "$BIN_DIR/VERSION")"

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

run_home() {
    local home="$1"
    shift
    HOME="$home" XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local/share" \
        DISPLAY= WAYLAND_DISPLAY= bash "$INSTALL" "$@"
}

make_old_target() {
    local target="$1"
    mkdir -p "$target/scripts" "$target/icons"
    cp "$BIN_DIR/ksearchgui" "$BIN_DIR/ksearchd" "$BIN_DIR/ksearchctl" "$target/"
    cp "$BIN_DIR/scripts/install_app_entry.sh" "$target/scripts/"
    cp "$BIN_DIR/icons/kylin-search.svg" "$target/icons/"
    printf '0.0.1\n' > "$target/VERSION"
}

# 1. --help 与 setup.sh 兼容包装
bash "$INSTALL" --help >/dev/null 2>&1 || fail "install.sh --help 失败"
bash "$SETUP" --help >/dev/null 2>&1 || fail "setup.sh 兼容包装 --help 失败"
echo "PASS install.sh/setup.sh 帮助"

# 2. --status 只读，不应创建任何目录
H1="$TMP/home-fresh"
mkdir -p "$H1"
output="$(HOME="$H1" XDG_CONFIG_HOME="$H1/.config" XDG_DATA_HOME="$H1/.local/share" \
    bash "$INSTALL" --status 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "--status 失败 (exit $status): $output"
echo "$output" | grep -Fq "已安装: 否" || fail "--status 未报告未安装: $output"
echo "$output" | grep -Fq "$H1/.local/opt/kylin-search" || fail "--status 默认路径不对: $output"
[ ! -e "$H1/.local" ] || fail "--status 不应创建 ~/.local"
echo "PASS --status 只读输出默认路径"

# 3. 首次默认安装：程序目录、应用菜单入口、图标、~/.local/bin 命令链接
output="$(run_home "$H1" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "首次默认安装失败 (exit $status): $output"
TARGET1="$H1/.local/opt/kylin-search"
for file in ksearchgui ksearchd ksearchctl install.sh setup.sh; do
    [ -e "$TARGET1/$file" ] || fail "默认安装缺少 $file"
done
[ -x "$TARGET1/ksearchgui" ] || fail "ksearchgui 不可执行"
[ -x "$TARGET1/ksearchd" ] || fail "ksearchd 不可执行"
[ -x "$TARGET1/ksearchctl" ] || fail "ksearchctl 不可执行"
[ -f "$H1/.local/share/applications/kylin-search.desktop" ] || fail "未创建应用菜单入口"
[ -f "$H1/.local/share/icons/hicolor/scalable/apps/kylin-search.svg" ] || fail "未创建应用图标"
[ "$(readlink "$H1/.local/bin/kylin-search")" = "$TARGET1/ksearchgui" ] || fail "kylin-search 命令链接不对"
[ "$(readlink "$H1/.local/bin/ksearchctl")" = "$TARGET1/ksearchctl" ] || fail "ksearchctl 命令链接不对"
[ "$(readlink "$H1/.local/bin/ksearchd")" = "$TARGET1/ksearchd" ] || fail "ksearchd 命令链接不对"
output="$(HOME="$H1" XDG_CONFIG_HOME="$H1/.config" XDG_DATA_HOME="$H1/.local/share" \
    bash "$INSTALL" --status 2>&1)"
echo "$output" | grep -Fq "已安装: 是" || fail "--status 未报告已安装: $output"
echo "$output" | grep -Fq "版本: $PKG_VERSION" || fail "--status 版本不对: $output"
echo "$output" | grep -Fq "应用菜单入口: 已安装" || fail "--status 菜单状态不对: $output"
echo "$output" | grep -Fq "命令 kylin-search: 已链接 -> $TARGET1/ksearchgui" || fail "--status 命令链接状态不对: $output"
echo "PASS 默认用户级安装（~/.local/opt + 菜单入口 + ~/.local/bin 命令）"

# 4. --no-menu：不创建应用菜单入口，但仍创建命令链接
H2="$TMP/home-nomenu"
mkdir -p "$H2"
output="$(run_home "$H2" --no-launch --no-menu 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "--no-menu 安装失败 (exit $status): $output"
TARGET2="$H2/.local/opt/kylin-search"
[ -x "$TARGET2/ksearchgui" ] || fail "--no-menu 安装后缺少 ksearchgui"
[ ! -f "$H2/.local/share/applications/kylin-search.desktop" ] || fail "--no-menu 不应创建菜单入口"
[ ! -f "$H2/.local/share/icons/hicolor/scalable/apps/kylin-search.svg" ] || fail "--no-menu 不应创建图标"
[ -L "$H2/.local/bin/kylin-search" ] || fail "--no-menu 仍应创建命令链接"
echo "PASS --no-menu"

# 5. 显式带空格目录、重复执行、安装目录内运行、setup.sh 兼容
H3="$TMP/home-space"
TARGET3="$TMP/My Apps/kylin-search"
mkdir -p "$H3" "$TMP/My Apps"
output="$(run_home "$H3" --target "$TARGET3" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "带空格目标安装失败 (exit $status): $output"
[ -x "$TARGET3/ksearchgui" ] || fail "带空格目标缺少 ksearchgui"
[ "$(readlink "$H3/.local/bin/kylin-search")" = "$TARGET3/ksearchgui" ] || fail "带空格目标命令链接不对"
output="$(HOME="$H3" XDG_CONFIG_HOME="$H3/.config" XDG_DATA_HOME="$H3/.local/share" \
    DISPLAY= WAYLAND_DISPLAY= bash "$TARGET3/setup.sh" --status 2>&1)"
echo "$output" | grep -Fq "已安装: 是" || fail "安装目录内 setup.sh --status 不对: $output"
output="$(HOME="$H3" XDG_CONFIG_HOME="$H3/.config" XDG_DATA_HOME="$H3/.local/share" \
    DISPLAY= WAYLAND_DISPLAY= bash "$TARGET3/install.sh" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "安装目录内重复运行失败 (exit $status): $output"
[ -x "$TARGET3/ksearchgui" ] || fail "重复运行后 ksearchgui 不可执行"
echo "PASS 带空格目标、安装目录内运行与 setup.sh 兼容"

# 6. 无图形会话时友好报错
if HOME="$H3" XDG_CONFIG_HOME="$H3/.config" XDG_DATA_HOME="$H3/.local/share" \
    DISPLAY= WAYLAND_DISPLAY= bash "$INSTALL" --target "$TARGET3" >"$TMP/nodisplay.out" 2>&1; then
    fail "无图形会话时本应失败"
fi
grep -Fq "未检测到图形会话" "$TMP/nodisplay.out" || fail "无图形会话错误提示不明确: $(cat "$TMP/nodisplay.out")"
echo "PASS 无图形会话提示"

# 7. 自动检测遗留目录 ~/apps/kylin-search 并原地升级，保留配置/数据
H4="$TMP/home-legacy"
TARGET4="$H4/apps/kylin-search"
mkdir -p "$H4/.config/kylin-search" "$H4/.local/share/kylin-search"
make_old_target "$TARGET4"
printf '[general]\n\n[root]\npath = %s\n' "$H4" > "$H4/.config/kylin-search/config.ini"
printf 'keep-data\n' > "$H4/.local/share/kylin-search/marker.txt"
output="$(run_home "$H4" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "遗留目录自动升级失败 (exit $status): $output"
echo "$output" | grep -Fq "已升级" || fail "遗留升级输出没有提示已升级: $output"
echo "$output" | grep -Fq "0.0.1 -> $PKG_VERSION" || fail "遗留升级缺少版本变更: $output"
[ "$(tr -d '[:space:]' < "$TARGET4/VERSION")" = "$PKG_VERSION" ] || fail "遗留升级后版本不对"
[ "$(tr -d '[:space:]' < "$TARGET4.bak/VERSION")" = "0.0.1" ] || fail "遗留升级没有保留旧备份"
[ -f "$H4/.config/kylin-search/config.ini" ] || fail "升级后配置丢失"
[ -f "$H4/.local/share/kylin-search/marker.txt" ] || fail "升级后数据丢失"
[ "$(readlink "$H4/.local/bin/kylin-search")" = "$TARGET4/ksearchgui" ] || fail "遗留升级后命令链接没指向原目录"
[ -f "$H4/.local/share/applications/kylin-search.desktop" ] || fail "遗留升级后未创建菜单入口"
echo "PASS 遗留 ~/apps/kylin-search 自动检测升级"

# 8. 从桌面入口自动检测目标（含空格路径）并升级
H5="$TMP/home-desktop"
mkdir -p "$H5/.config/kylin-search" "$H5/.local/share/applications"
TARGET5="$TMP/Existing Install/kylin-search"
make_old_target "$TARGET5"
printf 'config-keep\n' > "$H5/.config/kylin-search/config.ini"
cat > "$H5/.local/share/applications/kylin-search.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Kylin File Search
Exec="$TARGET5/ksearchgui"
Terminal=false
EOF
output="$(run_home "$H5" --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "桌面入口自动升级失败 (exit $status): $output"
echo "$output" | grep -Fq "已升级" || fail "桌面入口升级输出不对: $output"
[ "$(tr -d '[:space:]' < "$TARGET5/VERSION")" = "$PKG_VERSION" ] || fail "桌面入口升级后版本不对"
[ -x "$TARGET5/ksearchgui" ] || fail "桌面入口升级后缺少 ksearchgui"
[ "$(tr -d '[:space:]' < "$TARGET5.bak/VERSION")" = "0.0.1" ] || fail "桌面入口升级没有保留旧备份"
[ -f "$H5/.config/kylin-search/config.ini" ] || fail "桌面入口升级后配置丢失"
[ "$(readlink "$H5/.local/bin/kylin-search")" = "$TARGET5/ksearchgui" ] || fail "桌面入口升级后命令链接不对"
echo "PASS 从桌面入口自动检测升级"

# 9. 回滚到升级前版本
output="$(run_home "$H5" --rollback --no-launch 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "回滚失败 (exit $status): $output"
echo "$output" | grep -Fq "已回滚" || fail "回滚输出不对: $output"
[ "$(tr -d '[:space:]' < "$TARGET5/VERSION")" = "0.0.1" ] || fail "回滚后版本不是 0.0.1"
[ -x "$TARGET5/ksearchgui" ] || fail "回滚后 ksearchgui 不可执行"
[ "$(tr -d '[:space:]' < "$TARGET5.bak/VERSION")" = "$PKG_VERSION" ] || fail "回滚后备份目录不是升级前版本"
[ -f "$H5/.config/kylin-search/config.ini" ] || fail "回滚后配置丢失"
echo "PASS 回滚到升级前版本"

# 10. 在安装目录内执行 --uninstall：清除程序/菜单/链接/自启，保留配置/数据
mkdir -p "$H1/.config/kylin-search" "$H1/.local/share/kylin-search" "$H1/.config/autostart"
printf 'config-keep\n' > "$H1/.config/kylin-search/config.ini"
printf 'saved-keep\n' > "$H1/.local/share/kylin-search/saved.marker"
printf '[Desktop Entry]\nExec="%s/ksearchgui" --hidden\n' "$TARGET1" > "$H1/.config/autostart/ksearchgui.desktop"
printf '[Desktop Entry]\nExec="%s/ksearchd"\n' "$TARGET1" > "$H1/.config/autostart/ksearchd.desktop"
output="$(HOME="$H1" XDG_CONFIG_HOME="$H1/.config" XDG_DATA_HOME="$H1/.local/share" \
    DISPLAY= WAYLAND_DISPLAY= bash "$TARGET1/install.sh" --uninstall 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "安装目录内卸载失败 (exit $status): $output"
[ ! -e "$TARGET1" ] || fail "卸载后程序目录仍存在"
[ ! -e "$H1/.local/share/applications/kylin-search.desktop" ] || fail "卸载后菜单入口仍存在"
[ ! -e "$H1/.local/share/icons/hicolor/scalable/apps/kylin-search.svg" ] || fail "卸载后图标仍存在"
[ ! -L "$H1/.local/bin/kylin-search" ] || fail "卸载后 kylin-search 链接仍存在"
[ ! -L "$H1/.local/bin/ksearchctl" ] || fail "卸载后 ksearchctl 链接仍存在"
[ ! -L "$H1/.local/bin/ksearchd" ] || fail "卸载后 ksearchd 链接仍存在"
[ ! -e "$H1/.config/autostart/ksearchgui.desktop" ] || fail "卸载后界面自启仍存在"
[ ! -e "$H1/.config/autostart/ksearchd.desktop" ] || fail "卸载后守护进程自启仍存在"
[ -f "$H1/.config/kylin-search/config.ini" ] || fail "普通卸载不应删除配置"
[ -f "$H1/.local/share/kylin-search/saved.marker" ] || fail "普通卸载不应删除数据"
output="$(HOME="$H1" XDG_CONFIG_HOME="$H1/.config" XDG_DATA_HOME="$H1/.local/share" \
    bash "$INSTALL" --status 2>&1)"
echo "$output" | grep -Fq "已安装: 否" || fail "卸载后 --status 仍显示已安装: $output"
echo "PASS --uninstall 保留配置/数据并清理程序与入口"

# 11. --purge 清理配置与数据（在卸载后再次执行也应生效）
output="$(HOME="$H1" XDG_CONFIG_HOME="$H1/.config" XDG_DATA_HOME="$H1/.local/share" \
    bash "$INSTALL" --purge 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "--purge 失败 (exit $status): $output"
[ ! -e "$H1/.config/kylin-search" ] || fail "--purge 未清理配置目录"
[ ! -e "$H1/.local/share/kylin-search" ] || fail "--purge 未清理数据目录"
echo "PASS --purge 清理配置与数据"

# 12. --uninstall --purge 一次完成清理
mkdir -p "$H2/.config/kylin-search" "$H2/.local/share/kylin-search"
printf 'x\n' > "$H2/.config/kylin-search/config.ini"
printf 'x\n' > "$H2/.local/share/kylin-search/marker"
output="$(HOME="$H2" XDG_CONFIG_HOME="$H2/.config" XDG_DATA_HOME="$H2/.local/share" \
    bash "$TARGET2/install.sh" --uninstall --purge 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "--uninstall --purge 失败 (exit $status): $output"
[ ! -e "$TARGET2" ] || fail "卸载清除后程序目录仍存在"
[ ! -e "$H2/.config/kylin-search" ] || fail "--uninstall --purge 未清理配置"
[ ! -e "$H2/.local/share/kylin-search" ] || fail "--uninstall --purge 未清理数据"
[ ! -L "$H2/.local/bin/kylin-search" ] || fail "--uninstall --purge 未清理命令链接"
echo "PASS --uninstall --purge"

# 13. 图形安装启动器：文件属性与 %k 路径定位（空格/中文、file://+%20）
[ -x "$LAUNCHER" ] || fail "图形安装入口不可执行: $LAUNCHER"
grep -Fq 'Terminal=true' "$LAUNCHER" || fail "图形安装入口未设置 Terminal=true"
grep -Fq 'Name[zh_CN]=安装麒麟文件搜索' "$LAUNCHER" || fail "图形安装入口缺少中文名称"
grep -Fq 'Exec=' "$LAUNCHER" && grep -Fq '%k' "$LAUNCHER" || fail "图形安装入口 Exec 未使用 %k"
grep -Fq './install.sh' "$LAUNCHER" || fail "图形安装入口未调用 ./install.sh"
if grep '^Exec=' "$LAUNCHER" | grep -Eq '%[^k]'; then
    fail "图形安装入口 Exec 含有 %k 之外的字面 %（桌面入口字段码解析会破坏命令）"
fi
if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$LAUNCHER" || fail "desktop-file-validate 校验失败"
fi
LAUNCH_DIR="$TMP/带 空格 的目录/安装包 副本"
mkdir -p "$LAUNCH_DIR/scripts" "$LAUNCH_DIR/icons"
cp "$BIN_DIR/install.sh" "$BIN_DIR/setup.sh" "$BIN_DIR/ksearchgui" "$BIN_DIR/ksearchd" "$BIN_DIR/ksearchctl" \
    "$BIN_DIR/VERSION" "$LAUNCH_DIR/"
cp "$BIN_DIR/scripts/install_app_entry.sh" "$LAUNCH_DIR/scripts/"
cp "$BIN_DIR/icons/kylin-search.svg" "$LAUNCH_DIR/icons/"
cp "$LAUNCHER" "$LAUNCH_DIR/"
LAUNCH_DESKTOP="$LAUNCH_DIR/安装麒麟文件搜索.desktop"
H6="$TMP/home-launcher-raw"
mkdir -p "$H6"
output="$(HOME="$H6" XDG_CONFIG_HOME="$H6/.config" XDG_DATA_HOME="$H6/.local/share" \
    DISPLAY= WAYLAND_DISPLAY= bash -c 'p="${1#file://}"; cd "$(dirname "$p")" && exec bash ./install.sh --no-launch --no-menu' \
    dummy "$LAUNCH_DESKTOP" 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "通过本地路径 %k 启动安装失败 (exit $status): $output"
[ -x "$H6/.local/opt/kylin-search/ksearchgui" ] || fail "启动器 raw 路径安装后缺少 ksearchgui"
LAUNCH_DIR_URI="$TMP/launcher-uri/安装包"
mkdir -p "$LAUNCH_DIR_URI/scripts" "$LAUNCH_DIR_URI/icons"
cp "$BIN_DIR/install.sh" "$BIN_DIR/setup.sh" "$BIN_DIR/ksearchgui" "$BIN_DIR/ksearchd" "$BIN_DIR/ksearchctl" \
    "$BIN_DIR/VERSION" "$LAUNCH_DIR_URI/"
cp "$BIN_DIR/scripts/install_app_entry.sh" "$LAUNCH_DIR_URI/scripts/"
cp "$BIN_DIR/icons/kylin-search.svg" "$LAUNCH_DIR_URI/icons/"
cp "$LAUNCHER" "$LAUNCH_DIR_URI/"
LAUNCH_URI="file://$LAUNCH_DIR_URI/安装麒麟文件搜索.desktop"
H7="$TMP/home-launcher-uri"
mkdir -p "$H7"
output="$(HOME="$H7" XDG_CONFIG_HOME="$H7/.config" XDG_DATA_HOME="$H7/.local/share" \
    DISPLAY= WAYLAND_DISPLAY= bash -c 'p="${1#file://}"; cd "$(dirname "$p")" && exec bash ./install.sh --no-launch --no-menu' \
    dummy "$LAUNCH_URI" 2>&1)"
status=$?
[ "$status" -eq 0 ] || fail "通过 file:// URI %k 启动安装失败 (exit $status): $output"
[ -x "$H7/.local/opt/kylin-search/ksearchgui" ] || fail "启动器 URI 路径安装后缺少 ksearchgui"
echo "PASS 图形安装启动器与 %k 路径解析"

echo "ALL PASS"
