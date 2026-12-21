#!/usr/bin/env bash
# 麒麟文件搜索用户级安装/升级/回滚/卸载脚本（普通用户、无需 root）。
# - 安装/升级：复制程序到用户目录，创建应用菜单入口和 ~/.local/bin 命令链接，
#   然后打开首次配置向导（或启动界面）；
# - --rollback 回滚到升级前备份；--uninstall/--purge 移除程序；--status 查看状态。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET=""
TARGET_EXPLICIT=0
NO_LAUNCH=0
FORCE_SETUP=0
ROLLBACK=0
UNINSTALL=0
PURGE=0
STATUS=0
NO_MENU=0

usage() {
    cat <<'EOF'
用法: install.sh [选项]

安装/升级（默认）:
  install.sh                    安装或升级到当前用户目录，并启动首次配置向导/界面
  install.sh --target <目录>    指定安装/升级目标目录（默认自动检测已有安装；
                                新安装默认 ~/.local/opt/kylin-search）
  install.sh --setup            即使已有配置也强制打开首次配置/配置向导
  install.sh --no-launch        安装/升级完成后不启动界面
  install.sh --no-menu          不自动创建/刷新应用菜单入口（仅配合 --no-launch 或自定义场景）
  install.sh --rollback         回滚到上一次升级前的备份（<目标>.bak）

查看与卸载:
  install.sh --status           只读查看安装路径、版本、菜单/命令链接/自启状态
  install.sh --uninstall        移除程序、备份、应用菜单入口和命令链接，保留配置与数据
  install.sh --purge            同 --uninstall，并额外清理默认配置与数据目录
  install.sh -h, --help         显示帮助

说明:
  - 只写入当前用户目录（~/.local/opt、~/.local/bin、~/.local/share、~/.config），
    不修改系统目录，不需要 root；
  - 首次安装会创建应用菜单入口“麒麟文件搜索”和命令链接 kylin-search、ksearchctl、ksearchd；
  - 升级会保留 ~/.config/kylin-search 与 ~/.local/share/kylin-search 下的配置、历史和索引；
  - setup.sh 作为旧命令的兼容别名保留，效果与 install.sh 相同。
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --target)
            if [ $# -lt 2 ]; then
                echo "错误: --target 后面缺少目录" >&2
                exit 2
            fi
            TARGET="$2"
            TARGET_EXPLICIT=1
            shift 2
            ;;
        --target=*)
            TARGET="${1#--target=}"
            TARGET_EXPLICIT=1
            shift
            ;;
        --no-launch)
            NO_LAUNCH=1
            shift
            ;;
        --no-menu)
            NO_MENU=1
            shift
            ;;
        --setup)
            FORCE_SETUP=1
            shift
            ;;
        --rollback)
            ROLLBACK=1
            shift
            ;;
        --uninstall)
            UNINSTALL=1
            shift
            ;;
        --purge)
            UNINSTALL=1
            PURGE=1
            shift
            ;;
        --status)
            STATUS=1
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

if [ "$STATUS" -eq 1 ] && { [ "$UNINSTALL" -eq 1 ] || [ "$ROLLBACK" -eq 1 ]; }; then
    echo "错误: --status 不能与 --uninstall/--purge/--rollback 同时使用" >&2
    exit 2
fi
if [ "$ROLLBACK" -eq 1 ] && [ "$UNINSTALL" -eq 1 ]; then
    echo "错误: --rollback 不能与 --uninstall/--purge 同时使用" >&2
    exit 2
fi

if [ -z "${HOME:-}" ]; then
    echo "错误: HOME 未设置" >&2
    exit 2
fi

DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
BIN_HOME="$HOME/.local/bin"
DESKTOP_FILE="$DATA_HOME/applications/kylin-search.desktop"
ICON_FILE="$DATA_HOME/icons/hicolor/scalable/apps/kylin-search.svg"
AUTOSTART_GUI="$CONFIG_HOME/autostart/ksearchgui.desktop"
AUTOSTART_DAEMON="$CONFIG_HOME/autostart/ksearchd.desktop"
APP_CONFIG_DIR="$CONFIG_HOME/kylin-search"
APP_DATA_DIR="$DATA_HOME/kylin-search"
DEFAULT_TARGET="$HOME/.local/opt/kylin-search"
LEGACY_TARGET="$HOME/apps/kylin-search"

expand_home() {
    case "$1" in
        "~") printf '%s' "$HOME" ;;
        "~/"*) printf '%s/%s' "$HOME" "${1#\~/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

canonical_existing() {
    local path="$1"
    if [ -d "$path" ]; then
        (cd "$path" 2>/dev/null && pwd -P) || printf '%s' "${path%/}"
    else
        printf '%s' "${path%/}"
    fi
}

desktop_exec_path() {
    local desktop="$1"
    [ -f "$desktop" ] || return 1
    local line value path
    line="$(grep -m1 '^Exec=' "$desktop" 2>/dev/null || true)"
    value="${line#Exec=}"
    value="${value#"${value%%[![:space:]]*}"}"
    value="${value%"${value##*[![:space:]]}"}"
    if [ "${value#\"}" != "$value" ]; then
        value="${value#\"}"
        path="${value%%\"*}"
    else
        path="${value%% *}"
    fi
    path="${path//\\\"/\"}"
    path="${path//\\ / }"
    [ -n "$path" ] || return 1
    printf '%s' "$path"
}

detect_desktop_target() {
    local desktop="$DESKTOP_FILE"
    if [ ! -f "$desktop" ] && [ -f "$HOME/.local/share/applications/kylin-search.desktop" ]; then
        desktop="$HOME/.local/share/applications/kylin-search.desktop"
    fi
    [ -f "$desktop" ] || return 1
    local executable dir
    executable="$(desktop_exec_path "$desktop" 2>/dev/null || true)"
    [ -n "$executable" ] || return 1
    dir="$(dirname "$executable")"
    if [ -x "$dir/ksearchgui" ] || [ -f "$dir/VERSION" ]; then
        printf '%s' "$dir"
        return 0
    fi
    return 1
}

detect_bin_link_target() {
    local link="$BIN_HOME/kylin-search"
    [ -L "$link" ] || return 1
    local resolved dir
    resolved="$(readlink -f "$link" 2>/dev/null || true)"
    if [ -z "$resolved" ]; then
        resolved="$(readlink "$link" 2>/dev/null || true)"
    fi
    [ -n "$resolved" ] || return 1
    dir="$(dirname "$resolved")"
    if [ -x "$dir/ksearchgui" ] || [ -f "$dir/VERSION" ]; then
        printf '%s' "$dir"
        return 0
    fi
    return 1
}

resolve_target() {
    if [ "$TARGET_EXPLICIT" -eq 1 ]; then
        printf '%s' "$TARGET"
        return 0
    fi
    local detected
    if detected="$(detect_desktop_target)"; then
        printf '%s' "$detected"
        return 0
    fi
    if detected="$(detect_bin_link_target)"; then
        printf '%s' "$detected"
        return 0
    fi
    if [ -x "$LEGACY_TARGET/ksearchgui" ] || [ -f "$LEGACY_TARGET/VERSION" ]; then
        printf '%s' "$LEGACY_TARGET"
        return 0
    fi
    printf '%s' "$DEFAULT_TARGET"
}

escape_exec() {
    local value="$1"
    value="${value//\\/\\\\}"
    value="${value//\"/\\\"}"
    value="${value//\$/\\\$}"
    value="${value//\`/\\\`}"
    printf '%s' "$value"
}

stop_old_processes() {
    local target="$1"
    if [ -x "$target/ksearchctl" ]; then
        "$target/ksearchctl" shutdown >/dev/null 2>&1 || true
    fi
    if command -v pgrep >/dev/null 2>&1; then
        local pids pid
        pids="$(pgrep -f -- "$target/ksearchgui" 2>/dev/null || true)"
        for pid in $pids; do
            [ "$pid" = "$$" ] && continue
            kill -TERM "$pid" 2>/dev/null || true
        done
        pids="$(pgrep -f -- "$target/ksearchd" 2>/dev/null || true)"
        for pid in $pids; do
            [ "$pid" = "$$" ] && continue
            kill -TERM "$pid" 2>/dev/null || true
        done
    fi
    sleep 0.3
}

refresh_autostart_exec() {
    local target="$1"
    local autostart="$AUTOSTART_GUI"
    if [ -f "$autostart" ]; then
        local executable escaped
        executable="$target/ksearchgui"
        escaped="$(escape_exec "$executable")"
        cat > "$autostart" <<EOF
[Desktop Entry]
Type=Application
Name=Kylin Search
Comment=Kylin file search
Exec="$escaped" --hidden
Terminal=false
X-GNOME-Autostart-enabled=true
EOF
    fi
}

install_menu_entry() {
    local target="$1"
    if [ "$NO_MENU" -eq 1 ]; then
        return 0
    fi
    local script="$target/scripts/install_app_entry.sh"
    if [ ! -f "$script" ]; then
        echo "警告: 未找到应用菜单安装脚本: $script" >&2
        return 1
    fi
    local output
    if output="$(bash "$script" --app-dir "$target" 2>&1)"; then
        echo "已安装应用菜单入口: $DESKTOP_FILE"
        return 0
    fi
    echo "警告: 应用菜单入口安装失败: $output" >&2
    return 1
}

link_cli_command() {
    local name="$1"
    local binary="$2"
    local link="$BIN_HOME/$name"
    if [ ! -x "$binary" ]; then
        echo "警告: 找不到可执行文件，跳过命令链接 $name: $binary" >&2
        return 1
    fi
    if [ -L "$link" ]; then
        local current
        current="$(readlink "$link" 2>/dev/null || true)"
        if [ "$current" = "$binary" ]; then
            return 0
        fi
        echo "警告: $link 已存在并指向 $current，未覆盖" >&2
        return 1
    fi
    if [ -e "$link" ]; then
        echo "警告: $link 已存在（不是本程序的符号链接），未覆盖" >&2
        return 1
    fi
    if ! ln -s -- "$binary" "$link"; then
        echo "警告: 无法创建命令链接 $link" >&2
        return 1
    fi
    return 0
}

ensure_cli_links() {
    local target="$1"
    if ! mkdir -p -- "$BIN_HOME"; then
        echo "警告: 无法创建 $BIN_HOME，跳过命令链接" >&2
        return 0
    fi
    link_cli_command "kylin-search" "$target/ksearchgui" || true
    link_cli_command "ksearchctl" "$target/ksearchctl" || true
    link_cli_command "ksearchd" "$target/ksearchd" || true
    case ":$PATH:" in
        *":$BIN_HOME:"*) ;;
        *)
            echo "提示: $BIN_HOME 不在 PATH 中；如需要在终端直接运行 kylin-search/ksearchctl，可在 ~/.bashrc 加入："
            echo "  export PATH=\"\$HOME/.local/bin:\$PATH\""
            ;;
    esac
}

remove_cli_link() {
    local name="$1"
    local binary="$2"
    local link="$BIN_HOME/$name"
    [ -L "$link" ] || return 0
    local target_dir raw resolved
    target_dir="$(dirname "$binary")"
    raw="$(readlink "$link" 2>/dev/null || true)"
    resolved="$(readlink -f "$link" 2>/dev/null || true)"
    case "$raw" in
        "$binary"|"$target_dir/"*)
            rm -f -- "$link"
            return 0
            ;;
    esac
    case "$resolved" in
        "$binary"|"$target_dir/"*)
            rm -f -- "$link"
            return 0
            ;;
    esac
    return 0
}

remove_app_menu_entry() {
    local target="$1"
    if [ -f "$target/scripts/install_app_entry.sh" ]; then
        bash "$target/scripts/install_app_entry.sh" --uninstall >/dev/null 2>&1 || true
    fi
    rm -f -- "$DESKTOP_FILE" "$ICON_FILE"
}

link_status() {
    local name="$1"
    local binary="$2"
    local link="$BIN_HOME/$name"
    if [ -L "$link" ]; then
        local resolved
        resolved="$(readlink -f "$link" 2>/dev/null || readlink "$link" 2>/dev/null || true)"
        if [ "$resolved" = "$binary" ]; then
            printf '已链接 -> %s' "$binary"
        else
            printf '已链接但指向 %s' "$resolved"
        fi
    elif [ -e "$link" ]; then
        printf '已存在（不是本程序的符号链接）'
    else
        printf '未安装'
    fi
}

show_status() {
    local target="$1"
    local installed="否"
    local version="unknown"
    if [ -x "$target/ksearchgui" ] || [ -f "$target/VERSION" ]; then
        installed="是"
    fi
    if [ -f "$target/VERSION" ]; then
        version="$(tr -d '[:space:]' < "$target/VERSION" 2>/dev/null || echo unknown)"
        [ -n "$version" ] || version="unknown"
    fi
    local menu_state="未安装"
    local icon_state="未安装"
    [ -f "$DESKTOP_FILE" ] && menu_state="已安装"
    [ -f "$ICON_FILE" ] && icon_state="已安装"
    local auto_gui="未启用"
    local auto_daemon="未启用"
    [ -f "$AUTOSTART_GUI" ] && auto_gui="已启用"
    [ -f "$AUTOSTART_DAEMON" ] && auto_daemon="已启用"
    local config_state="不存在"
    local data_state="不存在"
    [ -d "$APP_CONFIG_DIR" ] && config_state="存在"
    [ -d "$APP_DATA_DIR" ] && data_state="存在"

    echo "安装路径: $target"
    echo "已安装: $installed"
    echo "版本: $version"
    echo "应用菜单入口: $menu_state ($DESKTOP_FILE)"
    echo "应用图标: $icon_state ($ICON_FILE)"
    echo "界面开机自启: $auto_gui ($AUTOSTART_GUI)"
    echo "守护进程开机自启: $auto_daemon ($AUTOSTART_DAEMON)"
    echo "命令 kylin-search: $(link_status "kylin-search" "$target/ksearchgui")"
    echo "命令 ksearchctl: $(link_status "ksearchctl" "$target/ksearchctl")"
    echo "命令 ksearchd: $(link_status "ksearchd" "$target/ksearchd")"
    echo "配置目录: $config_state ($APP_CONFIG_DIR)"
    echo "数据目录: $data_state ($APP_DATA_DIR)"
}

uninstall_app() {
    local target="$1"
    case "$target" in
        ""|"/"|"$HOME"|"$HOME/"|"$HOME/.local"|"$HOME/.local/"|"$HOME/.local/opt"|"$HOME/.local/opt/")
            echo "错误: 拒绝卸载不安全的目标路径: $target" >&2
            return 2
            ;;
    esac

    local found=0
    if [ -e "$target" ]; then
        if [ ! -x "$target/ksearchgui" ] && [ ! -f "$target/VERSION" ] \
            && [ ! -f "$target/install.sh" ] && [ ! -f "$target/setup.sh" ]; then
            echo "错误: 目标目录看起来不是麒麟文件搜索安装目录: $target" >&2
            return 2
        fi
        found=1
    fi
    if [ -f "$DESKTOP_FILE" ] || [ -f "$ICON_FILE" ] || [ -f "$AUTOSTART_GUI" ] \
        || [ -f "$AUTOSTART_DAEMON" ] || [ -L "$BIN_HOME/kylin-search" ] \
        || [ -L "$BIN_HOME/ksearchctl" ] || [ -L "$BIN_HOME/ksearchd" ]; then
        found=1
    fi

    if [ "$found" -eq 0 ] && [ "$PURGE" -eq 0 ]; then
        echo "未发现已安装的麒麟文件搜索程序（路径: $target）"
        return 0
    fi

    stop_old_processes "$target"
    remove_cli_link "kylin-search" "$target/ksearchgui"
    remove_cli_link "ksearchctl" "$target/ksearchctl"
    remove_cli_link "ksearchd" "$target/ksearchd"
    remove_app_menu_entry "$target"
    rm -f -- "$AUTOSTART_GUI" "$AUTOSTART_DAEMON"

    if [ -d "$target" ]; then
        rm -rf -- "$target"
    fi
    if [ -d "${target}.bak" ]; then
        rm -rf -- "${target}.bak"
    fi
    echo "已卸载程序: $target"

    if [ "$PURGE" -eq 1 ]; then
        rm -rf -- "$APP_CONFIG_DIR" "$APP_DATA_DIR"
        echo "已清理配置目录: $APP_CONFIG_DIR"
        echo "已清理数据目录: $APP_DATA_DIR"
    else
        echo "已保留配置与数据: $APP_CONFIG_DIR, $APP_DATA_DIR"
        echo "如需同时清理，请重新运行安装包中的 install.sh --purge，或在卸载前使用 --uninstall --purge"
    fi
    return 0
}

# 解析目标路径（只读，不创建目录）
TARGET="$(resolve_target)"
TARGET="$(expand_home "$TARGET")"
if [ -z "$TARGET" ]; then
    echo "错误: 无法确定安装目录" >&2
    exit 2
fi
TARGET="$(canonical_existing "$TARGET")"

if [ "$STATUS" -eq 1 ]; then
    show_status "$TARGET"
    exit 0
fi
if [ "$UNINSTALL" -eq 1 ]; then
    uninstall_app "$TARGET"
    exit $?
fi

BACKUP_ABS="${TARGET}.bak"
HAS_CONFIG=0
if [ -f "$APP_CONFIG_DIR/config.ini" ] || [ -f "$CONFIG_HOME/kylin-search/config.ini" ]; then
    HAS_CONFIG=1
fi

# 回滚模式
if [ "$ROLLBACK" -eq 1 ]; then
    if [ ! -d "$BACKUP_ABS" ] || [ ! -x "$BACKUP_ABS/ksearchgui" ]; then
        echo "错误: 没有可回滚的备份目录: $BACKUP_ABS" >&2
        exit 2
    fi
    if [ -e "$TARGET" ] && [ ! -d "$TARGET" ]; then
        echo "错误: 安装路径不是目录，无法回滚: $TARGET" >&2
        exit 2
    fi
    if [ ! -d "$TARGET" ]; then
        echo "错误: 当前安装目录不存在，无法回滚: $TARGET" >&2
        exit 2
    fi
    TARGET_ABS="$(cd "$TARGET" && pwd -P)"
    BACKUP_ABS="${TARGET_ABS}.bak"
    stop_old_processes "$TARGET_ABS"
    CURRENT_VERSION="$(cat "$TARGET_ABS/VERSION" 2>/dev/null || echo unknown)"
    SWAP_TMP="${TARGET_ABS}.rollback.$$"
    if ! mv -- "$TARGET_ABS" "$SWAP_TMP"; then
        echo "错误: 无法移动当前目录进行回滚" >&2
        exit 2
    fi
    if ! mv -- "$BACKUP_ABS" "$TARGET_ABS"; then
        mv -- "$SWAP_TMP" "$TARGET_ABS" 2>/dev/null || true
        echo "错误: 无法恢复备份目录" >&2
        exit 2
    fi
    if ! mv -- "$SWAP_TMP" "$BACKUP_ABS"; then
        rm -rf -- "$SWAP_TMP" 2>/dev/null || true
    fi
    refresh_autostart_exec "$TARGET_ABS"
    install_menu_entry "$TARGET_ABS" || true
    ensure_cli_links "$TARGET_ABS"
    RESTORED_VERSION="$(cat "$TARGET_ABS/VERSION" 2>/dev/null || echo unknown)"
    echo "已回滚: $TARGET_ABS ($CURRENT_VERSION -> $RESTORED_VERSION)"
    if [ "$NO_LAUNCH" -eq 1 ]; then
        exit 0
    fi
    if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
        echo "未检测到图形会话，未启动界面。" >&2
        exit 0
    fi
    if [ -f "$APP_CONFIG_DIR/config.ini" ] || [ -f "$CONFIG_HOME/kylin-search/config.ini" ]; then
        if [ "$FORCE_SETUP" -eq 0 ]; then
            nohup "$TARGET_ABS/ksearchgui" >/dev/null 2>&1 &
            echo "已启动回滚后的界面。"
            exit 0
        fi
    fi
    "$TARGET_ABS/ksearchgui" --setup
    exit $?
fi

# 安装/升级：定位源程序
SOURCE_DIR=""
if [ -x "$SCRIPT_DIR/ksearchgui" ] && [ -f "$SCRIPT_DIR/VERSION" ]; then
    SOURCE_DIR="$SCRIPT_DIR"
elif [ -x "$SCRIPT_DIR/../ksearchgui" ] && [ -f "$SCRIPT_DIR/../VERSION" ]; then
    SOURCE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
elif [ -x "$SCRIPT_DIR/../phase2/gui/build/ksearchgui" ]; then
    SOURCE_DIR="$(cd "$SCRIPT_DIR/../phase2/gui/build" && pwd)"
else
    echo "错误: 找不到程序文件 ksearchgui。请在解压后的程序包目录里运行 install.sh。" >&2
    exit 2
fi
SOURCE_ABS="$(cd "$SOURCE_DIR" && pwd -P)"
PACKAGE_VERSION="unknown"
if [ -f "$SOURCE_ABS/VERSION" ]; then
    PACKAGE_VERSION="$(tr -d '[:space:]' < "$SOURCE_ABS/VERSION" 2>/dev/null)"
    [ -n "$PACKAGE_VERSION" ] || PACKAGE_VERSION="unknown"
fi

TARGET="$(expand_home "$TARGET")"
if [ -z "$TARGET" ]; then
    TARGET="$DEFAULT_TARGET"
fi
if ! mkdir -p -- "$(dirname "$TARGET")"; then
    echo "错误: 无法创建安装目录的父目录: $(dirname "$TARGET")" >&2
    exit 2
fi
if [ -e "$TARGET" ] && [ ! -d "$TARGET" ]; then
    echo "错误: 目标路径已存在但不是目录: $TARGET" >&2
    exit 2
fi
mkdir -p -- "$TARGET"
TARGET_ABS="$(cd "$TARGET" && pwd -P)"
BACKUP_ABS="${TARGET_ABS}.bak"

HAS_EXISTING=0
if [ -x "$TARGET_ABS/ksearchgui" ] || [ -f "$TARGET_ABS/VERSION" ]; then
    HAS_EXISTING=1
fi
OLD_VERSION="unknown"
if [ -f "$TARGET_ABS/VERSION" ]; then
    OLD_VERSION="$(tr -d '[:space:]' < "$TARGET_ABS/VERSION" 2>/dev/null)"
    [ -n "$OLD_VERSION" ] || OLD_VERSION="unknown"
fi
if [ -f "$APP_CONFIG_DIR/config.ini" ] || [ -f "$CONFIG_HOME/kylin-search/config.ini" ]; then
    HAS_CONFIG=1
else
    HAS_CONFIG=0
fi

IS_UPGRADE=0
if [ "$HAS_EXISTING" -eq 1 ] && [ "$SOURCE_ABS" != "$TARGET_ABS" ]; then
    IS_UPGRADE=1
fi

if [ "$SOURCE_ABS" != "$TARGET_ABS" ]; then
    if [ "$HAS_EXISTING" -eq 1 ]; then
        STAGE="${TARGET_ABS}.new.$$"
        rm -rf -- "$STAGE"
        if ! mkdir -p -- "$STAGE"; then
            echo "错误: 无法创建临时升级目录: $STAGE" >&2
            exit 2
        fi
        if ! cp -a -- "$SOURCE_ABS"/. "$STAGE"/; then
            rm -rf -- "$STAGE"
            echo "错误: 复制新版本文件失败" >&2
            exit 2
        fi
        stop_old_processes "$TARGET_ABS"
        if [ -e "$BACKUP_ABS" ]; then
            rm -rf -- "$BACKUP_ABS"
        fi
        if ! mv -- "$TARGET_ABS" "$BACKUP_ABS"; then
            rm -rf -- "$STAGE"
            echo "错误: 无法备份旧版本目录 $TARGET_ABS" >&2
            exit 2
        fi
        if ! mv -- "$STAGE" "$TARGET_ABS"; then
            mv -- "$BACKUP_ABS" "$TARGET_ABS" 2>/dev/null || true
            rm -rf -- "$STAGE"
            echo "错误: 无法替换为新版本目录" >&2
            exit 2
        fi
        echo "已升级: $TARGET_ABS ($OLD_VERSION -> $PACKAGE_VERSION)"
        echo "旧版本已备份到: $BACKUP_ABS"
        echo "如需回滚可运行: bash \"$TARGET_ABS/install.sh\" --rollback --no-launch"
    else
        echo "正在复制程序到: $TARGET_ABS"
        if ! cp -a -- "$SOURCE_ABS"/. "$TARGET_ABS"/; then
            echo "错误: 复制程序文件失败" >&2
            exit 2
        fi
        echo "程序已安装到: $TARGET_ABS (版本 $PACKAGE_VERSION)"
    fi
else
    echo "程序目录即目标目录: $TARGET_ABS"
fi

chmod +x "$TARGET_ABS/ksearchgui" "$TARGET_ABS/ksearchd" "$TARGET_ABS/ksearchctl" 2>/dev/null || true
if [ -f "$TARGET_ABS/scripts/install_app_entry.sh" ]; then
    chmod +x "$TARGET_ABS/scripts/install_app_entry.sh" 2>/dev/null || true
fi
for script_name in install.sh setup.sh; do
    if [ -f "$TARGET_ABS/$script_name" ]; then
        chmod +x "$TARGET_ABS/$script_name" 2>/dev/null || true
    fi
done

install_menu_entry "$TARGET_ABS" || true
ensure_cli_links "$TARGET_ABS"
if [ "$HAS_EXISTING" -eq 1 ]; then
    refresh_autostart_exec "$TARGET_ABS"
fi

if [ "$NO_LAUNCH" -eq 1 ]; then
    echo "已跳过启动界面（--no-launch）。"
    [ "$IS_UPGRADE" -eq 0 ] && echo "以后可运行: \"$TARGET_ABS/ksearchgui\" --setup 或 kylin-search"
    exit 0
fi

if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    echo "错误: 未检测到图形会话（DISPLAY/WAYLAND_DISPLAY 均为空），无法启动界面。" >&2
    echo "请在麒麟桌面终端中重新运行本脚本，或设置 DISPLAY 后执行: \"$TARGET_ABS/ksearchgui\"" >&2
    exit 2
fi

if [ "$FORCE_SETUP" -eq 1 ] || [ "$HAS_CONFIG" -eq 0 ]; then
    echo "正在打开安装/首次配置向导…"
    "$TARGET_ABS/ksearchgui" --setup
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "错误: 配置向导退出异常 (exit $status)" >&2
        exit "$status"
    fi
    echo "安装与首次配置向导已结束。"
    echo "以后可以从应用菜单“麒麟文件搜索”启动，或运行: kylin-search"
else
    echo "检测到已有配置，正在启动麒麟文件搜索…"
    nohup "$TARGET_ABS/ksearchgui" >/dev/null 2>&1 &
    echo "已启动。如果窗口未出现，请查看系统托盘或从应用菜单“麒麟文件搜索”打开。"
fi
