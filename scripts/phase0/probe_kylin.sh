#!/usr/bin/env bash
# 麒麟 V10 阶段 0 只读环境探测脚本。
#
# 约束：
#   - 不使用 sudo，不安装软件，不修改 sysctl、配置或任何文件；
#   - 只读取系统信息和已安装软件包数据库，结果打印到标准输出；
#   - 默认不遍历用户目录。只有显式传入 --count DIR 才统计目录项数量，
#     统计内容只输出数量，不输出文件名。
#
# 用法：
#   bash probe_kylin.sh
#   bash probe_kylin.sh --count /home/me/Documents /data/work
#   bash probe_kylin.sh > kylin-probe.txt

set -u
umask 077

COUNT_DIRS=()
while [ "$#" -gt 0 ]; do
    case "$1" in
        --count)
            shift
            if [ "$#" -eq 0 ]; then
                echo "--count 后面需要至少一个目录" >&2
                exit 2
            fi
            case "$1" in
                --*|-h)
                    echo "--count 后面需要至少一个目录" >&2
                    exit 2
                    ;;
            esac
            while [ "$#" -gt 0 ]; do
                case "$1" in
                    --*) break ;;
                    *) COUNT_DIRS+=("$1"); shift ;;
                esac
            done
            ;;
        -h|--help)
            sed -n '2,13p' "$0" | sed 's/^# \{0,1\}//'
            exit 0
            ;;
        *)
            echo "未知参数: $1（使用 --help 查看用法）" >&2
            exit 2
            ;;
    esac
done

have() { command -v "$1" >/dev/null 2>&1; }

maybe_timeout() {
    if have timeout; then
        timeout 10 "$@"
    else
        "$@"
    fi
}

section() {
    printf '\n===== %s =====\n' "$1"
}

kv() {
    # 去掉换行，避免值把后续输出冲乱
    local value
    value=$(printf '%s' "${2:-未知}" | tr '\r\n' '  ' | sed 's/  */ /g; s/^ //; s/ $//')
    printf '%-34s %s\n' "$1:" "${value:-未知}"
}

first_line() {
    head -n 1 | tr -d '\r'
}

file_value() {
    # file_value PATH KEY，用于 /etc/os-release 这类 KEY="VALUE" 文件
    local file=$1 key=$2
    [ -r "$file" ] || { printf '未知'; return; }
    sed -n "s/^${key}=//p" "$file" | first_line | sed 's/^"//; s/"$//'
}

proc_value() {
    # proc_value /proc/meminfo MemTotal
    local file=$1 key=$2
    [ -r "$file" ] || { printf '未知'; return; }
    awk -v k="$key" '$1 == k ":" { print $2, $3; exit }' "$file"
}

pkgver() {
    if have dpkg-query; then
        dpkg-query -W -f='${Version}' "$1" 2>/dev/null || true
    fi
}

show_pkg() {
    local version
    version=$(pkgver "$1")
    if [ -n "$version" ]; then
        kv "$1" "$version"
    else
        kv "$1" "未安装或包名不同"
    fi
}

show_version_command() {
    # show_version_command 标签 命令...
    local label=$1
    shift
    if have "$1"; then
        local output
        output=$(maybe_timeout "$@" 2>&1 | head -n 2 | tr '\n' ' ')
        kv "$label" "${output:-命令无输出}"
    else
        kv "$label" "未安装"
    fi
}

kv "报告时间" "$(date '+%Y-%m-%d %H:%M:%S %z')"
kv "运行身份" "uid=$(id -u)，不使用 root"

section "1. 系统与硬件"
kv "发行版" "$(file_value /etc/os-release PRETTY_NAME)"
kv "发行版 ID" "$(file_value /etc/os-release ID) $(file_value /etc/os-release VERSION_ID)"
kv "内核" "$(uname -srm)"
kv "内核构建" "$(uname -v)"
kv "架构" "$(uname -m)"
kv "glibc" "$(getconf GNU_LIBC_VERSION 2>/dev/null || ldd --version 2>/dev/null | first_line)"
kv "CPU 型号" "$(awk -F: '/^model name/ { sub(/^[ \t]+/, "", $2); print $2; exit }' /proc/cpuinfo 2>/dev/null)"
kv "逻辑 CPU 数" "$(getconf _NPROCESSORS_ONLN 2>/dev/null || nproc 2>/dev/null)"
if [ -r /proc/meminfo ]; then
    kv "内存总量" "$(proc_value /proc/meminfo MemTotal)"
    kv "内存可用" "$(proc_value /proc/meminfo MemAvailable)"
    kv "Swap 总量" "$(proc_value /proc/meminfo SwapTotal)"
fi
[ -r /sys/class/dmi/id/product_name ] && kv "整机型号" "$(cat /sys/class/dmi/id/product_name 2>/dev/null)"
[ -r /sys/class/dmi/id/sys_vendor ] && kv "整机厂商" "$(cat /sys/class/dmi/id/sys_vendor 2>/dev/null)"
if have systemd-detect-virt; then
    kv "虚拟化检测" "$(maybe_timeout systemd-detect-virt 2>/dev/null || true)"
fi
kv "主机名（仅排查用）" "$(cat /proc/sys/kernel/hostname 2>/dev/null)"

section "2. 会话与桌面"
kv "XDG_SESSION_TYPE" "${XDG_SESSION_TYPE:-未设置}"
kv "XDG_CURRENT_DESKTOP" "${XDG_CURRENT_DESKTOP:-未设置}"
kv "XDG_SESSION_DESKTOP" "${XDG_SESSION_DESKTOP:-未设置}"
kv "DESKTOP_SESSION" "${DESKTOP_SESSION:-未设置}"
kv "DISPLAY" "${DISPLAY:-未设置}"
kv "WAYLAND_DISPLAY" "${WAYLAND_DISPLAY:-未设置}"
kv "会话是否可用 loginctl" "$(have loginctl && echo 是 || echo 否)"
kv "会话结论" "$(if [ "${XDG_SESSION_TYPE:-}" = "wayland" ] || [ -n "${WAYLAND_DISPLAY:-}" ]; then echo '疑似 Wayland/XWayland，全局快捷键方案需实测'; elif [ -n "${DISPLAY:-}" ]; then echo 'X11 会话，可直接抓全局快捷键'; else echo '未检测到图形会话，请在桌面终端中重新运行'; fi)"

section "3. UKUI、Peony 与 Qt"
show_pkg ukui-session-manager
show_pkg ukui-desktop-environment
show_pkg peony
show_pkg libqt5core5a
show_pkg libqt5gui5
show_pkg libqt5widgets5
show_pkg libqt5x11extras5
show_pkg qtbase5-dev
show_pkg qttools5-dev
show_pkg qtwayland5
for qmake_bin in qmake-qt5 qmake; do
    if have "$qmake_bin"; then
        kv "$qmake_bin 路径" "$(command -v "$qmake_bin")"
        kv "$qmake_bin QT_VERSION" "$(maybe_timeout "$qmake_bin" -query QT_VERSION 2>/dev/null || true)"
        kv "$qmake_bin 插件目录" "$(maybe_timeout "$qmake_bin" -query QT_INSTALL_PLUGINS 2>/dev/null || true)"
    fi
done
if have pkg-config; then
    kv "pkg-config Qt5Core" "$(pkg-config --modversion Qt5Core 2>/dev/null || echo 未找到)"
fi

qt_plugins=""
for candidate in \
    "$(maybe_timeout qmake-qt5 -query QT_INSTALL_PLUGINS 2>/dev/null || true)" \
    "$(maybe_timeout qmake -query QT_INSTALL_PLUGINS 2>/dev/null || true)" \
    /usr/lib/x86_64-linux-gnu/qt5/plugins \
    /usr/lib64/qt5/plugins \
    /usr/lib/qt5/plugins; do
    if [ -n "$candidate" ] && [ -d "$candidate" ]; then
        qt_plugins=$candidate
        break
    fi
done
kv "实际 Qt 插件目录" "${qt_plugins:-未找到}"
if [ -n "$qt_plugins" ]; then
    for sub in platforms platforminputcontexts platformthemes imageformats; do
        if [ -d "$qt_plugins/$sub" ]; then
            # 只列系统插件文件名，不涉及用户数据
            kv "Qt 插件 $sub" "$(ls -1 "$qt_plugins/$sub" 2>/dev/null | tr '\n' ' ')"
        else
            kv "Qt 插件 $sub" "目录不存在"
        fi
    done
fi

section "4. 输入法"
kv "QT_IM_MODULE" "${QT_IM_MODULE:-未设置}"
kv "GTK_IM_MODULE" "${GTK_IM_MODULE:-未设置}"
kv "XMODIFIERS" "${XMODIFIERS:-未设置}"
for pkg in fcitx fcitx5 fcitx-frontend-qt5 fcitx5-frontend-qt5 ibus; do
    show_pkg "$pkg"
done

section "5. 文件系统与存储"
if have findmnt; then
    kv "根文件系统" "$(maybe_timeout findmnt -rn -o TARGET,SOURCE,FSTYPE,OPTIONS -T / 2>/dev/null | first_line)"
    kv "HOME 所在文件系统" "$(maybe_timeout findmnt -rn -o TARGET,SOURCE,FSTYPE,OPTIONS -T "$HOME" 2>/dev/null | first_line)"
else
    kv "findmnt" "未安装，改用 df/挂载表"
    kv "根文件系统" "$(df -PT / 2>/dev/null | awk 'NR==2 {print $1, $2}')"
    kv "HOME 文件系统" "$(df -PT "$HOME" 2>/dev/null | awk 'NR==2 {print $1, $2}')"
fi
if [ -r /proc/self/mountinfo ]; then
    kv "挂载点总数" "$(wc -l < /proc/self/mountinfo)"
fi
printf '\n-- 挂载表（目标、类型、来源；已省略 proc/sysfs/cgroup 等伪文件系统）--\n'
if have findmnt; then
    maybe_timeout findmnt -rn -o TARGET,FSTYPE,SOURCE 2>/dev/null | \
        awk '$2 !~ /^(proc|sysfs|devtmpfs|devpts|tmpfs|cgroup|cgroup2|pstore|securityfs|debugfs|tracefs|configfs|fusectl|mqueue|hugetlbfs|autofs|binfmt_misc|rpc_pipefs|nsfs|efivarfs|bpf)$/'
else
    awk '{ for (i = 7; i <= NF; i++) if ($i == "-") { print $5, $(i+1), $3; break } }' /proc/self/mountinfo | \
        awk '$2 !~ /^(proc|sysfs|devtmpfs|devpts|tmpfs|cgroup|cgroup2|pstore|securityfs|debugfs|tracefs|configfs|fusectl|mqueue|hugetlbfs|autofs|binfmt_misc|rpc_pipefs|nsfs|efivarfs|bpf)$/'
fi
printf '\n-- 常见共享/可移动文件系统类型（需要单独设计索引策略）--\n'
if have findmnt; then
    maybe_timeout findmnt -rn -o TARGET,FSTYPE,SOURCE 2>/dev/null | \
        awk '$2 ~ /^(nfs.*|cifs|smb3|sshfs|fuse\..*|vfat|exfat|ntfs|ntfs3|fuseblk|iso9660|udf)$/'
fi
printf '\n'
kv "HOME 可用空间" "$(df -h "$HOME" 2>/dev/null | awk 'NR==2 {print $4 " / " $2}')"
kv "HOME inode 可用" "$(df -i "$HOME" 2>/dev/null | awk 'NR==2 {print $4 " / " $2}')"
kv "HOME 可写（access 检查）" "$([ -w "$HOME" ] && echo 是 || echo 否)"
kv "XDG_DATA_HOME" "${XDG_DATA_HOME:-$HOME/.local/share}"
kv "索引数据目录可写" "$([ -w "${XDG_DATA_HOME:-$HOME/.local/share}" ] && echo 是 || echo 否或不存在)"
kv "XDG_RUNTIME_DIR" "${XDG_RUNTIME_DIR:-未设置}"
kv "XDG_RUNTIME_DIR 可写" "$([ -n "${XDG_RUNTIME_DIR:-}" ] && [ -w "$XDG_RUNTIME_DIR" ] && echo 是 || echo 否或未设置)"
printf '\n-- 块设备（ROTA=1 表示旋转介质）--\n'
if have lsblk; then
    maybe_timeout lsblk -dn -o NAME,ROTA,TRAN,SIZE,MODEL 2>/dev/null
fi

section "6. inotify 与进程限制"
for key in max_user_watches max_user_instances max_queued_events; do
    kv "fs.inotify.$key" "$(cat "/proc/sys/fs/inotify/$key" 2>/dev/null || echo 不可读)"
done
kv "fs.file-max" "$(cat /proc/sys/fs/file-max 2>/dev/null || echo 不可读)"
kv "ulimit -n" "$(ulimit -n 2>/dev/null || echo 未知)"
printf '%s\n' "备注: inotify 限额按 UID 在同类程序间共享，不能只看本程序占用。"

section "7. 内核能力（与变更监听相关）"
kv "内核版本" "$(uname -r)"
kv "fanotify 按名称上报事件的最低要求" "Linux 5.9（FAN_REPORT_DFID_NAME）"
kv "结论（仅按版本判断）" "$(if [ "$(uname -r | cut -d. -f1)" -gt 5 ] 2>/dev/null || { [ "$(uname -r | cut -d. -f1)" -eq 5 ] && [ "$(uname -r | cut -d. -f2)" -ge 9 ]; } 2>/dev/null; then echo '版本满足，但仍需权限和实际测试'; else echo '版本低于 5.9：不能按父目录+文件名上报变更，inotify+对账为主'; fi)"
if [ -r "/boot/config-$(uname -r)" ]; then
    kv "CONFIG_FANOTIFY" "$(grep -E '^CONFIG_FANOTIFY=' "/boot/config-$(uname -r)" 2>/dev/null | cut -d= -f2)"
    kv "CONFIG_INOTIFY_USER" "$(grep -E '^CONFIG_INOTIFY_USER=' "/boot/config-$(uname -r)" 2>/dev/null | cut -d= -f2)"
else
    kv "内核配置" "不可读（/boot/config-$(uname -r)）"
fi
kv "挂起能力" "$(cat /sys/power/state 2>/dev/null || echo 不可读)"

section "8. Peony 与桌面集成线索"
for dir in /usr/lib/x86_64-linux-gnu/peony /usr/lib64/peony /usr/lib/peony /usr/share/peony "$HOME/.local/share/peony" "$HOME/.config/peony"; do
    if [ -d "$dir" ]; then
        kv "目录存在" "$dir"
    fi
done
for dir in /usr/lib/x86_64-linux-gnu/peony /usr/lib64/peony /usr/lib/peony /usr/share/peony; do
    if [ -d "$dir" ] && [ -n "$(ls -A "$dir" 2>/dev/null | head -n 1)" ]; then
        kv "$dir 内容" "$(ls -1 "$dir" 2>/dev/null | head -n 40 | tr '\n' ' ')"
    fi
done
if have dpkg; then
    kv "Peony 包内扩展相关文件" "$(dpkg -L peony 2>/dev/null | grep -Ei 'plugin|extension|menu' | head -n 40 | tr '\n' ' ')"
fi
for service_dir in /usr/share/dbus-1/services /usr/share/dbus-1/system-services; do
    if [ -d "$service_dir" ]; then
        found=$(grep -l 'org.freedesktop.FileManager1' "$service_dir"/*.service 2>/dev/null | tr '\n' ' ')
        kv "FileManager1 服务定义 ($service_dir)" "${found:-未找到}"
    fi
done
kv "xdg-open" "$(have xdg-open && echo 存在 || echo 未安装)"
kv "gio" "$(have gio && echo 存在 || echo 未安装)"
kv "gdbus" "$(have gdbus && echo 存在 || echo 未安装)"
kv "X11 抓键工具（检查用）" "$(have xdotool && echo xdotool存在 || echo xdotool未安装)"

section "9. 构建工具链（用于判断虚拟机内能否直接构建）"
show_version_command rustc rustc --version
show_version_command cargo cargo --version
show_version_command gcc gcc --version
show_version_command g++ g++ --version
show_version_command cmake cmake --version
show_version_command make make --version
show_version_command pkg-config pkg-config --version
show_version_command python3 python3 --version
show_version_command git git --version
kv "Rust target（host）" "$( { have rustc && rustc -vV 2>/dev/null | awk -F': ' '/^host:/ {print $2}'; } || true)"

if [ "${#COUNT_DIRS[@]}" -gt 0 ]; then
    section "10. 可选目录统计（只输出计数）"
    printf '%s\n' "说明: 不跟随符号链接，不跨文件系统；无权限的目录会被跳过，计数可能偏低。"
    printf '%s\n' "大目录可能耗时较长，脚本不会中止它。"
    for dir in "${COUNT_DIRS[@]}"; do
        if [ ! -d "$dir" ]; then
            kv "$dir" "不存在或不是目录"
            continue
        fi
        start=$(date +%s)
        counts=$(find "$dir" -xdev -mindepth 1 -printf '%y\n' 2>/dev/null | \
            awk 'BEGIN { f=0; d=0; o=0 } $0=="f" { f++ } $0=="d" { d++ } $0!="f" && $0!="d" { o++ } END { printf "文件=%d 目录=%d 其他=%d", f, d, o }')
        end=$(date +%s)
        kv "$dir" "$counts，耗时=$((end - start))s（可能不含无权限目录）"
    done
fi

printf '\n===== 探测结束（未修改系统）=====\n'
