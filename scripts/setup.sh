#!/usr/bin/env bash
# 麒麟文件搜索引导安装脚本（普通用户、无需 root）。
# 将程序包复制到用户目录（默认 ~/apps/kylin-search），然后打开图形化首次配置向导。

set -u

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
TARGET="${HOME:-}/apps/kylin-search"
NO_LAUNCH=0

usage() {
    cat <<'EOF'
用法: setup.sh [选项]

选项:
  --target <目录>   安装目标目录（默认 ~/apps/kylin-search）
  --no-launch       只复制程序文件，不启动图形化首次配置向导
  -h, --help        显示帮助

说明:
  - 只写入当前用户目录，不修改系统目录，不需要 root；
  - 复制完成后会启动 `ksearchgui --setup`，在图形向导中：
      选择索引根目录、可选启用内容搜索、设置配额，
      并可创建应用菜单入口和开机自动启动；
  - 向导完成后守护进程和主界面会自动启动。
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
            shift 2
            ;;
        --target=*)
            TARGET="${1#--target=}"
            shift
            ;;
        --no-launch)
            NO_LAUNCH=1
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

if [ -z "$TARGET" ]; then
    TARGET="$HOME/apps/kylin-search"
fi
case "$TARGET" in
    "~") TARGET="$HOME" ;;
    "~/"*) TARGET="$HOME/${TARGET#\~/}" ;;
esac

SOURCE_DIR=""
if [ -x "$SCRIPT_DIR/ksearchgui" ]; then
    SOURCE_DIR="$SCRIPT_DIR"
elif [ -x "$SCRIPT_DIR/../ksearchgui" ]; then
    SOURCE_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
else
    echo "错误: 找不到程序文件 ksearchgui。请在解压后的程序包目录里运行 setup.sh。" >&2
    exit 2
fi
SOURCE_ABS="$(cd "$SOURCE_DIR" && pwd -P)"

if ! mkdir -p -- "$TARGET"; then
    echo "错误: 无法创建安装目录 $TARGET" >&2
    exit 2
fi
TARGET_ABS="$(cd "$TARGET" && pwd -P)"

if [ "$SOURCE_ABS" != "$TARGET_ABS" ]; then
    case "$TARGET_ABS" in
        "$SOURCE_ABS"/*)
            echo "错误: 目标目录不能位于源目录内部: $TARGET_ABS" >&2
            exit 2
            ;;
    esac
    case "$SOURCE_ABS" in
        "$TARGET_ABS"/*)
            # 已经在目标目录的子目录内，无需复制
            ;;
        *)
            echo "正在复制程序到: $TARGET_ABS"
            if ! cp -a -- "$SOURCE_ABS"/. "$TARGET_ABS"/; then
                echo "错误: 复制程序文件失败" >&2
                exit 2
            fi
            ;;
    esac
fi

chmod +x "$TARGET_ABS/ksearchgui" "$TARGET_ABS/ksearchd" "$TARGET_ABS/ksearchctl" 2>/dev/null || true
if [ -f "$TARGET_ABS/scripts/install_app_entry.sh" ]; then
    chmod +x "$TARGET_ABS/scripts/install_app_entry.sh" 2>/dev/null || true
fi

echo "程序已安装到: $TARGET_ABS"
if [ "$NO_LAUNCH" -eq 1 ]; then
    echo "已跳过启动图形化首次配置（--no-launch）。"
    echo "以后可运行: \"$TARGET_ABS/ksearchgui\" --setup"
    exit 0
fi

if [ -z "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}" ]; then
    echo "错误: 未检测到图形会话（DISPLAY/WAYLAND_DISPLAY 均为空），无法打开配置向导。" >&2
    echo "请在麒麟桌面终端中重新运行本脚本，或设置 DISPLAY 后执行: \"$TARGET_ABS/ksearchgui\" --setup" >&2
    exit 2
fi

echo "正在打开安装/首次配置向导…"
"$TARGET_ABS/ksearchgui" --setup
status=$?
if [ "$status" -ne 0 ]; then
    echo "错误: 配置向导退出异常 (exit $status)" >&2
    exit "$status"
fi
echo "安装与首次配置向导已结束。"
echo "以后可以从应用菜单“麒麟文件搜索”启动，或运行: \"$TARGET_ABS/ksearchgui\""
