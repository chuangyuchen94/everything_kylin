#!/usr/bin/env bash
# 麒麟文件搜索安装/升级脚本（普通用户、无需 root）。
# - 首次使用：复制程序到用户目录并打开首次配置引导向导；
# - 已安装过：自动检测原安装目录，停止旧进程，备份旧版本并原地升级，保留配置/索引；
# - --rollback 可回滚到上一次升级前的版本。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET=""
TARGET_EXPLICIT=0
NO_LAUNCH=0
FORCE_SETUP=0
ROLLBACK=0

usage() {
    cat <<'EOF'
用法: setup.sh [选项]

选项:
  --target <目录>   安装/升级目标目录（默认自动检测已有安装；否则 ~/apps/kylin-search）
  --setup           即使已有配置也强制打开首次配置/配置向导
  --no-launch       安装/升级完成后不启动界面
  --rollback        回滚到上一次升级前的备份（需要存在 <目标>.bak）
  -h, --help        显示帮助

首次安装:
  - 只写入当前用户目录，不修改系统目录，不需要 root；
  - 复制完成后启动 `ksearchgui --setup`，在图形向导中：
      选择索引根目录、可选启用内容搜索、设置配额，
      并可创建应用菜单入口和开机自动启动；
  - 向导完成后守护进程和主界面会自动启动。

升级:
  - 自动检测已有安装目录（应用菜单入口或 ~/apps/kylin-search）；
  - 停止旧的守护进程/界面，把旧程序目录备份为 `<目标>.bak`，复制新版本；
  - 保留 ~/.config/kylin-search 与 ~/.local/share/kylin-search 下的配置、历史和索引；
  - 配置已存在时直接启动新版本界面（不再弹出配置向导），需要改配置用 --setup。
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
        --setup)
            FORCE_SETUP=1
            shift
            ;;
        --rollback)
            ROLLBACK=1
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

if [ -z "${HOME:-}" ]; then
    echo "错误: HOME 未设置" >&2
    exit 2
fi

SOURCE_DIR=""
if [ -x "$SCRIPT_DIR/ksearchgui" ] && [ -f "$SCRIPT_DIR/VERSION" ]; then
    SOURCE_DIR="$SCRIPT_DIR"
elif [ -x "$SCRIPT_DIR/../ksearchgui" ] && [ -f "$SCRIPT_DIR/../VERSION" ]; then
    SOURCE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
elif [ -x "$SCRIPT_DIR/../phase2/gui/build/ksearchgui" ]; then
    SOURCE_DIR="$(cd "$SCRIPT_DIR/../phase2/gui/build" && pwd)"
else
    echo "错误: 找不到程序文件 ksearchgui。请在解压后的程序包目录里运行 setup.sh。" >&2
    exit 2
fi
SOURCE_ABS="$(cd "$SOURCE_DIR" && pwd -P)"
PACKAGE_VERSION="unknown"
if [ -f "$SOURCE_ABS/VERSION" ]; then
    PACKAGE_VERSION="$(cat "$SOURCE_ABS/VERSION" 2>/dev/null | tr -d '[:space:]')"
fi
[ -n "$PACKAGE_VERSION" ] || PACKAGE_VERSION="unknown"

expand_home() {
    case "$1" in
        "~") printf '%s' "$HOME" ;;
        "~/"*) printf '%s/%s' "$HOME" "${1#\~/}" ;;
        *) printf '%s' "$1" ;;
    esac
}

DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
DESKTOP_FILE="$DATA_HOME/applications/kylin-search.desktop"
CONFIG_FILE="$CONFIG_HOME/kylin-search/config.ini"

detect_existing_target() {
    local desktop="$DESKTOP_FILE"
    if [ ! -f "$desktop" ] && [ -f "$HOME/.local/share/applications/kylin-search.desktop" ]; then
        desktop="$HOME/.local/share/applications/kylin-search.desktop"
    fi
    if [ -f "$desktop" ]; then
        local line value path dir
        line="$(grep -m1 '^Exec=' "$desktop" 2>/dev/null || true)"
        value="${line#Exec=}"
        # 去掉首尾空白
        value="${value#"${value%%[![:space:]]*}"}"
        value="${value%"${value##*[![:space:]]}"}"
        if [ "${value#\"}" != "$value" ]; then
            value="${value#\"}"
            path="${value%%\"*}"
        else
            path="${value%% *}"
        fi
        # 还原常见的 desktop 转义
        path="${path//\\\"/\"}"
        path="${path//\\ / }"
        if [ -n "$path" ]; then
            dir="$(dirname "$path")"
            if [ -x "$dir/ksearchgui" ]; then
                printf '%s' "$dir"
                return 0
            fi
        fi
    fi
    return 1
}

if [ -z "$TARGET" ]; then
    if detected="$(detect_existing_target)"; then
        TARGET="$detected"
    else
        TARGET="$HOME/apps/kylin-search"
    fi
fi
TARGET="$(expand_home "$TARGET")"
if [ -z "$TARGET" ]; then
    TARGET="$HOME/apps/kylin-search"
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
    OLD_VERSION="$(cat "$TARGET_ABS/VERSION" 2>/dev/null | tr -d '[:space:]')"
    [ -n "$OLD_VERSION" ] || OLD_VERSION="unknown"
fi
HAS_CONFIG=0
if [ -f "$CONFIG_FILE" ]; then
    HAS_CONFIG=1
fi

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
    local autostart="$CONFIG_HOME/autostart/ksearchgui.desktop"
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

refresh_desktop_entry() {
    local target="$1"
    local desktop_file="$DATA_HOME/applications/kylin-search.desktop"
    if [ ! -f "$desktop_file" ] && [ -f "$HOME/.local/share/applications/kylin-search.desktop" ]; then
        desktop_file="$HOME/.local/share/applications/kylin-search.desktop"
    fi
    if [ -f "$desktop_file" ] && [ -f "$target/scripts/install_app_entry.sh" ]; then
        bash "$target/scripts/install_app_entry.sh" --app-dir "$target" >/dev/null 2>&1 || true
    fi
}

# 回滚模式
if [ "$ROLLBACK" -eq 1 ]; then
    if [ ! -d "$BACKUP_ABS" ] || [ ! -x "$BACKUP_ABS/ksearchgui" ]; then
        echo "错误: 没有可回滚的备份目录: $BACKUP_ABS" >&2
        exit 2
    fi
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
    refresh_desktop_entry "$TARGET_ABS"
    RESTORED_VERSION="$(cat "$TARGET_ABS/VERSION" 2>/dev/null || echo unknown)"
    echo "已回滚: $TARGET_ABS ($CURRENT_VERSION -> $RESTORED_VERSION)"
    if [ "$NO_LAUNCH" -eq 1 ]; then
        exit 0
    fi
    if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
        echo "未检测到图形会话，未启动界面。" >&2
        exit 0
    fi
    if [ -f "$CONFIG_FILE" ] && [ "$FORCE_SETUP" -eq 0 ]; then
        nohup "$TARGET_ABS/ksearchgui" >/dev/null 2>&1 &
        echo "已启动回滚后的界面。"
    else
        "$TARGET_ABS/ksearchgui" --setup
    fi
    exit $?
fi

# 首次安装或升级
IS_UPGRADE=0
if [ "$HAS_EXISTING" -eq 1 ] && [ "$SOURCE_ABS" != "$TARGET_ABS" ]; then
    IS_UPGRADE=1
fi

if [ "$SOURCE_ABS" != "$TARGET_ABS" ]; then
    if [ "$HAS_EXISTING" -eq 1 ]; then
        # 升级：先复制到同级临时目录，再替换目标目录并保留一份 .bak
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
        echo "如需回滚可运行: bash \"$TARGET_ABS/setup.sh\" --rollback --no-launch"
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
if [ -f "$TARGET_ABS/setup.sh" ]; then
    chmod +x "$TARGET_ABS/setup.sh" 2>/dev/null || true
fi
if [ "$HAS_EXISTING" -eq 1 ]; then
    refresh_desktop_entry "$TARGET_ABS"
    refresh_autostart_exec "$TARGET_ABS"
fi

if [ "$NO_LAUNCH" -eq 1 ]; then
    echo "已跳过启动界面（--no-launch）。"
    [ "$IS_UPGRADE" -eq 0 ] && echo "以后可运行: \"$TARGET_ABS/ksearchgui\" --setup"
    exit 0
fi

if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    echo "错误: 未检测到图形会话（DISPLAY/WAYLAND_DISPLAY 均为空），无法启动界面。" >&2
    echo "请在麒麟桌面终端中重新运行本脚本，或设置 DISPLAY 后执行: \"$TARGET_ABS/ksearchgui\"" >&2
    exit 2
fi

if [ "$FORCE_SETUP" -eq 1 ] || [ ! -f "$CONFIG_FILE" ]; then
    echo "正在打开安装/首次配置向导…"
    "$TARGET_ABS/ksearchgui" --setup
    status=$?
    if [ "$status" -ne 0 ]; then
        echo "错误: 配置向导退出异常 (exit $status)" >&2
        exit "$status"
    fi
    echo "安装与首次配置向导已结束。"
    echo "以后可以从应用菜单“麒麟文件搜索”启动，或运行: \"$TARGET_ABS/ksearchgui\""
else
    echo "检测到已有配置，正在启动麒麟文件搜索…"
    nohup "$TARGET_ABS/ksearchgui" >/dev/null 2>&1 &
    echo "已启动。如果窗口未出现，请查看系统托盘或从应用菜单“麒麟文件搜索”打开。"
fi
