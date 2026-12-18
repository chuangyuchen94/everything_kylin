#!/usr/bin/env bash
# 安装/卸载当前用户的麒麟文件搜索应用菜单入口和图标（只写用户目录，不需要 root）。
# 用法:
#   bash scripts/install_app_entry.sh [--app-dir <包含 ksearchgui 的目录>]
#   bash scripts/install_app_entry.sh --uninstall
# 也可在仓库开发目录运行（自动尝试 phase2/gui/build）。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
APP_DIR=""
UNINSTALL=0

usage() {
    cat <<'EOF'
用法: install_app_entry.sh [选项]

选项:
  --app-dir <目录>   指定包含 ksearchgui 的程序目录（默认自动查找）
  --uninstall        卸载当前用户的应用菜单入口和图标
  -h, --help         显示帮助

只写入当前用户目录：
  $XDG_DATA_HOME/applications/kylin-search.desktop
  $XDG_DATA_HOME/icons/hicolor/scalable/apps/kylin-search.svg
不修改系统目录，不需要 root。
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --app-dir)
            if [ $# -lt 2 ]; then
                echo "错误: --app-dir 后面缺少目录" >&2
                exit 2
            fi
            APP_DIR="$2"
            shift 2
            ;;
        --app-dir=*)
            APP_DIR="${1#--app-dir=}"
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "错误: 未知参数 $1" >&2
            usage >&2
            exit 2
            ;;
    esac
done

if [ -z "${HOME:-}" ] && [ "$UNINSTALL" -eq 0 ]; then
    echo "错误: HOME 未设置" >&2
    exit 2
fi
if [ -z "${HOME:-}" ]; then
    echo "错误: HOME 未设置" >&2
    exit 2
fi

DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
APPS_DIR="$DATA_HOME/applications"
ICONS_DIR="$DATA_HOME/icons/hicolor/scalable/apps"
DESKTOP_FILE="$APPS_DIR/kylin-search.desktop"
ICON_DEST="$ICONS_DIR/kylin-search.svg"

if [ "$UNINSTALL" -eq 1 ]; then
    removed=0
    if [ -f "$DESKTOP_FILE" ]; then
        rm -f -- "$DESKTOP_FILE"
        echo "已移除应用菜单入口: $DESKTOP_FILE"
        removed=1
    fi
    if [ -f "$ICON_DEST" ]; then
        rm -f -- "$ICON_DEST"
        echo "已移除图标: $ICON_DEST"
        removed=1
    fi
    if [ "$removed" -eq 0 ]; then
        echo "未找到已安装的应用菜单入口或图标，无需卸载"
    fi
    exit 0
fi

if [ -z "$APP_DIR" ]; then
    for candidate in \
        "$SCRIPT_DIR" \
        "$SCRIPT_DIR/.." \
        "$SCRIPT_DIR/../phase2/gui/build"; do
        if [ -x "$candidate/ksearchgui" ]; then
            APP_DIR="$candidate"
            break
        fi
    done
fi

if [ -z "$APP_DIR" ]; then
    echo "错误: 找不到 ksearchgui，请用 --app-dir 指定程序目录" >&2
    exit 2
fi
if ! (cd "$APP_DIR" 2>/dev/null); then
    echo "错误: 程序目录不存在: $APP_DIR" >&2
    exit 2
fi
APP_DIR="$(cd "$APP_DIR" && pwd -P)"
GUI="$APP_DIR/ksearchgui"
if [ ! -x "$GUI" ]; then
    echo "错误: 找不到可执行文件: $GUI" >&2
    exit 2
fi

ICON_SOURCE=""
for candidate in \
    "$SCRIPT_DIR/icons/kylin-search.svg" \
    "$SCRIPT_DIR/../icons/kylin-search.svg" \
    "$SCRIPT_DIR/../phase2/gui/icons/kylin-search.svg" \
    "$APP_DIR/icons/kylin-search.svg" \
    "$APP_DIR/phase2/gui/icons/kylin-search.svg"; do
    if [ -f "$candidate" ]; then
        ICON_SOURCE="$candidate"
        break
    fi
done
if [ -z "$ICON_SOURCE" ]; then
    echo "错误: 找不到图标 kylin-search.svg" >&2
    exit 2
fi

escape_exec() {
    local value="$1"
    value="${value//\\/\\\\}"
    value="${value//\"/\\\"}"
    value="${value//\$/\\\$}"
    value="${value//\`/\\\`}"
    printf '%s' "$value"
}

if ! mkdir -p -- "$APPS_DIR" "$ICONS_DIR"; then
    echo "错误: 无法创建用户目录 $APPS_DIR 或 $ICONS_DIR" >&2
    exit 2
fi
if ! cp -f -- "$ICON_SOURCE" "$ICON_DEST"; then
    echo "错误: 无法安装图标到 $ICON_DEST" >&2
    exit 2
fi
chmod 644 "$ICON_DEST" 2>/dev/null || true

TEMP_FILE="$DESKTOP_FILE.tmp.$$"
{
    printf '[Desktop Entry]\n'
    printf 'Type=Application\n'
    printf 'Version=1.0\n'
    printf 'Name=Kylin File Search\n'
    printf 'Name[zh_CN]=麒麟文件搜索\n'
    printf 'GenericName=File Search\n'
    printf 'GenericName[zh_CN]=文件搜索\n'
    printf 'Comment=Instant file and content search\n'
    printf 'Comment[zh_CN]=文件名与内容即时搜索\n'
    printf 'Exec="%s"\n' "$(escape_exec "$GUI")"
    printf 'Icon=%s\n' "$ICON_DEST"
    printf 'Terminal=false\n'
    printf 'Categories=Utility;FileTools;\n'
    printf 'StartupNotify=true\n'
} > "$TEMP_FILE" || {
    echo "错误: 无法写入 $TEMP_FILE" >&2
    rm -f -- "$TEMP_FILE"
    exit 2
}
chmod 644 "$TEMP_FILE" 2>/dev/null || true
if ! mv -f -- "$TEMP_FILE" "$DESKTOP_FILE"; then
    echo "错误: 无法安装应用菜单入口到 $DESKTOP_FILE" >&2
    rm -f -- "$TEMP_FILE"
    exit 2
fi

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APPS_DIR" >/dev/null 2>&1 || true
fi

echo "已安装应用菜单入口: $DESKTOP_FILE"
echo "已安装图标: $ICON_DEST"
echo "程序路径: $GUI"
echo "如果应用菜单没有立即显示，请重新登录桌面会话或稍候再查看。"
