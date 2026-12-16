#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""阶段 0 合成语料生成器。

生成大量空/稀疏文件，用于测量：
  - 初次遍历（readdir）耗时
  - 目录对账（stat）耗时
  - 文件名索引体积、内存与查询延迟
  - 目录数量和 inotify watch 需求

重要说明：
  - 文件是空文件或 ftruncate 出来的稀疏文件，不占实际数据块，
    因此只适合文件名/元数据基准，不能用于全文内容读取或磁盘 IO 带宽基准。
  - 只写入 --root 指定的目录，不碰其他位置。
  - 默认先 --dry-run 看计划；真正写入需要显式加 --yes。
  - 同一 root 可重复运行同一命令，已存在的文件会跳过，可续跑。
"""

import argparse
import errno
import json
import math
import multiprocessing
import os
import stat
import sys
import time

MARKER_NAME = ".phase0-corpus.json"
FORMAT_VERSION = 1
MAX_DEPTH = 12

# 目录名用词；数字后缀保证同一父目录下不重名
DIR_WORDS = [
    "项目", "资料", "部门", "年度", "客户", "设计", "归档", "测试",
    "报告", "财务", "合同", "会议", "照片", "视频", "备份", "培训",
]

ZH_WORDS = [
    "项目", "报告", "合同", "会议", "记录", "设计", "预算", "客户",
    "资料", "测试", "图片", "视频", "财务", "年度", "总结", "方案",
    "发票", "采购", "人事", "培训", "通知", "备份", "归档", "草稿",
    "数据", "清单", "计划", "评审", "需求", "验收", "排期", "预算表",
]

EN_WORDS = [
    "report", "design", "budget", "meeting", "notes", "invoice", "project",
    "final", "draft", "backup", "photo", "video", "data", "test", "archive",
    "client", "plan", "summary", "review", "spec", "roadmap", "weekly",
    "quarterly", "analysis", "proposal", "contract", "checklist", "export",
    "import", "sample", "release", "schedule",
]

# 权重合计必须为 100
EXTENSIONS = [
    ("txt", 22), ("pdf", 9), ("docx", 9), ("xlsx", 7), ("pptx", 4),
    ("jpg", 10), ("png", 6), ("mp4", 3), ("zip", 5), ("md", 6),
    ("log", 5), ("csv", 4), ("json", 3), ("mp3", 2), ("psd", 1),
    ("rs", 1), ("py", 1), ("c", 1), ("dat", 1),
]

# 中英文、大小写、Unicode 规范化、空格和特殊符号文件名。
# 其中大小写不同和 NFC/NFD 不同的名称在大小写不敏感的文件系统上会冲突，
# 因此只允许在 ext4/xfs/btrfs 这类目标文件系统上使用。
EDGE_NAMES = [
    "普通文件.txt",
    "带 空格 的 文件.txt",
    "混合Case_Report_Final.PDF",
    "混合case_report_final.pdf",
    "表情符号_😀_测试.txt",
    "café_NFC.txt",
    "café_NFD.txt",
    "括号(测试)[v2]{final}.txt",
    "引号'单'与\"双\".md",
    "符号#&%+=@!~.log",
    ".隐藏文件.txt",
    "双层..点点.txt",
    "分号;逗号,感叹!.txt",
    "反斜杠\\路径.txt",
    "全角ＡＢＣ１２３.txt",
    "UPPER.TXT",
    "upper.txt",
    "单字符a",
    "a",
    "-连字符开头.txt",
    "前后 空格 .txt",
    "制表\t符.txt",
    "长文件名_" + ("测" * 70) + ".txt",
    "结尾空格.txt ",
]

# 输出固定用 UTF-8，避免 SSH 或 cron 的 C locale 下打印中文失败。
for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        try:
            _stream.reconfigure(encoding="utf-8", errors="backslashreplace")
        except (AttributeError, ValueError):
            pass

MASK64 = (1 << 64) - 1
_SPARSE_SIZES = (0, 0, 0, 512, 4096, 65536, 1048576)

_EXT_CUMULATIVE = []
_total = 0
for _ext, _weight in EXTENSIONS:
    _total += _weight
    _EXT_CUMULATIVE.append((_total, _ext))
if _total != 100:
    raise RuntimeError("扩展名权重之和必须为 100")


def mix64(x):
    """确定性 64 位混合，不依赖 Python 的随机数实现版本。"""
    x = (x + 0x9E3779B97F4A7C15) & MASK64
    x = ((x ^ (x >> 30)) * 0xBF58476D1CE4E5B9) & MASK64
    x = ((x ^ (x >> 27)) * 0x94D049BB133111EB) & MASK64
    return (x ^ (x >> 31)) & MASK64


def file_name(index, seed):
    """由文件序号确定性生成一个包含中英文的普通文件名。"""
    h = mix64((index * 0x9E3779B97F4A7C15 + seed) & MASK64)
    word_a = ZH_WORDS[h % len(ZH_WORDS)]
    h >>= 8
    word_b = EN_WORDS[h % len(EN_WORDS)]
    h >>= 8
    if (h & 3) == 0:
        word_b = ZH_WORDS[(h >> 2) % len(ZH_WORDS)]
    sep_choices = ("_", "-", " ", "")
    sep = sep_choices[(h >> 4) & 3]

    h_ext = mix64((index ^ seed ^ 0xD1B54A32D192ED03) & MASK64)
    pick = h_ext % 100
    ext = "dat"
    for cumulative, candidate in _EXT_CUMULATIVE:
        if pick < cumulative:
            ext = candidate
            break

    version = "_v2" if (index % 37 == 0) else ""
    return "%s%s%s%s_%08d%s.%s" % (word_a, sep, word_b, sep, index, version, ext)


def sparse_size(index, seed):
    h = mix64((index ^ (seed << 1) ^ 0xA0761D6478BD642F) & MASK64)
    return _SPARSE_SIZES[h % len(_SPARSE_SIZES)]


def leaf_directory_parts(depth, fanout, leaf):
    """叶子目录序号转换为相对 root 的目录片列表。"""
    parts = ["structured"]
    remaining = leaf
    for level in range(1, depth + 1):
        div = fanout ** (depth - level)
        digit = (remaining // div) % fanout
        remaining %= div
        word = DIR_WORDS[(digit + level * 3) % len(DIR_WORDS)]
        parts.append("L%d-%s-%02d" % (level, word, digit))
    return parts


def count_directories(leaves, depth, fanout):
    """只统计 structured 下的目录数，不含 root 和各附加目录。"""
    total = 0
    for level in range(1, depth + 1):
        div = fanout ** (depth - level)
        if leaves > 0:
            total += (leaves + div - 1) // div
    return total


def ceil_log(base, value):
    if value <= 1:
        return 1
    depth = 0
    capacity = 1
    while capacity < value:
        capacity *= base
        depth += 1
    return depth


def decode_mount_path(text):
    """解码 /proc/self/mountinfo 中 \\040 这类八进制转义。"""
    out = []
    i = 0
    while i < len(text):
        if text[i] == "\\" and i + 3 < len(text):
            chunk = text[i + 1:i + 4]
            if all(c in "01234567" for c in chunk):
                out.append(chr(int(chunk, 8)))
                i += 4
                continue
        out.append(text[i])
        i += 1
    return "".join(out)


def filesystem_type(path):
    """返回包含 path 的文件系统类型；非 Linux 或读取失败返回 None。"""
    try:
        with open("/proc/self/mountinfo", "r", encoding="utf-8", errors="replace") as handle:
            lines = handle.readlines()
    except OSError:
        return None
    best_mount = ""
    best_type = None
    for line in lines:
        left, _, right = line.partition(" - ")
        if not _:
            continue
        fields = left.split()
        right_fields = right.split()
        if len(fields) < 5 or not right_fields:
            continue
        mount_point = decode_mount_path(fields[4])
        fs_type = right_fields[0]
        if path == mount_point or path.startswith(mount_point.rstrip("/") + "/"):
            if len(mount_point) >= len(best_mount):
                best_mount = mount_point
                best_type = fs_type
    return best_type


def build_plan(count, files_per_leaf, fanout, depth, seed, enable_big, enable_edge):
    if count < 1:
        raise ValueError("--count 必须大于 0")
    if files_per_leaf < 1 or files_per_leaf > 5000:
        raise ValueError("--files-per-leaf 取值范围为 1..5000")
    if fanout < 2 or fanout > 256:
        raise ValueError("--fanout 取值范围为 2..256")
    if depth < 0 or depth > MAX_DEPTH:
        raise ValueError("--depth 取 0（自动）或 1..%d" % MAX_DEPTH)

    big_files = min(int(count * 0.01), 20000) if enable_big and count >= 100 else 0
    remaining = count - big_files

    edge_files = 0
    if enable_edge:
        edge_files = min(len(EDGE_NAMES), remaining // 1000)
    structured_files = remaining - edge_files

    leaves = (structured_files + files_per_leaf - 1) // files_per_leaf if structured_files else 0
    resolved_depth = depth
    if resolved_depth == 0:
        resolved_depth = ceil_log(fanout, leaves) if leaves else 1
        resolved_depth = max(1, resolved_depth)
    capacity = fanout ** resolved_depth
    if leaves > capacity:
        raise ValueError(
            "目录容量不足：depth=%d, fanout=%d 最多容纳 %d 个叶子目录，需要 %d 个；请增大 --depth 或 --fanout"
            % (resolved_depth, fanout, capacity, leaves)
        )
    if leaves > 0 and capacity > max(leaves * 1000, 10 ** 9):
        raise ValueError("depth 过大，目录空间几乎全部浪费；请减小 --depth")

    structured_dir_count = count_directories(leaves, resolved_depth, fanout) if leaves else 0
    extra_dirs = 0
    if leaves:
        extra_dirs += 1  # structured 本身
    if big_files:
        extra_dirs += 1
    if edge_files:
        extra_dirs += 1
    total_dirs = 1 + extra_dirs + structured_dir_count  # 含 root
    total_entries = count + total_dirs + 1  # 文件 + 目录 + 标记文件

    return {
        "count": count,
        "seed": seed,
        "files_per_leaf": files_per_leaf,
        "fanout": fanout,
        "depth": resolved_depth,
        "big_files": big_files,
        "edge_files": edge_files,
        "structured_files": structured_files,
        "leaves": leaves,
        "structured_dirs": structured_dir_count,
        "total_dirs": total_dirs,
        "total_entries": total_entries,
    }


def config_for_marker(plan, enable_big, enable_edge):
    return {
        "count": plan["count"],
        "seed": plan["seed"],
        "files_per_leaf": plan["files_per_leaf"],
        "fanout": plan["fanout"],
        "depth": plan["depth"],
        "big_dir": bool(enable_big),
        "edge_cases": bool(enable_edge),
    }


def is_under(path, parent):
    parent = parent.rstrip("/")
    if parent == "":
        parent = "/"
    return path == parent or path.startswith(parent.rstrip("/") + "/")


def validate_root(raw_root, home):
    root = os.path.abspath(os.path.expanduser(raw_root))
    if os.path.islink(root):
        raise ValueError("--root 不能是符号链接: %s" % root)
    real = os.path.realpath(root)

    protected_exact = {
        "/", "/home", "/root", "/tmp", "/var", "/usr", "/etc", "/opt",
        "/boot", "/dev", "/proc", "/sys", "/run", "/bin", "/sbin", "/lib",
        "/lib64", "/media", "/mnt", "/srv",
    }
    if real in protected_exact:
        raise ValueError("拒绝对系统目录或公共顶层目录运行: %s" % real)
    for prefix in ("/proc", "/sys", "/dev", "/boot"):
        if is_under(real, prefix):
            raise ValueError("拒绝在虚拟文件系统或启动分区下创建语料: %s" % real)
    if home and (real == home or is_under(home, real)):
        raise ValueError("--root 不能等于用户家目录，也不能是家目录的父目录: %s" % real)
    if os.path.lexists(real) and not os.path.isdir(real):
        raise ValueError("--root 已存在但不是目录: %s" % real)
    return real


def read_marker(root):
    path = os.path.join(root, MARKER_NAME)
    if not os.path.lexists(path):
        return None, None
    try:
        with open(path, "r", encoding="utf-8") as handle:
            data = json.load(handle)
    except (OSError, ValueError) as exc:
        return None, "无法读取已有标记文件 %s: %s" % (path, exc)
    if not isinstance(data, dict) or data.get("tool") != "phase0-corpus":
        return None, "已有标记文件不是本工具生成的，拒绝写入: %s" % path
    return data, None


def check_writable_location(root):
    """确认 root 或它最近的已存在父目录当前用户可写；不创建任何文件。"""
    probe = root
    while not os.path.exists(probe):
        parent = os.path.dirname(probe)
        if parent == probe:
            break
        probe = parent
    if not os.path.isdir(probe):
        return "路径层级中的 %s 不是目录，无法创建语料" % probe
    if not os.access(probe, os.W_OK | os.X_OK):
        if probe == root:
            return "当前用户对目录 %s 没有写权限，无法写入语料" % probe
        return "当前用户对 %s 没有写权限，无法在其中创建 %s" % (probe, root)
    return None


def check_space(root, plan, skip):
    if skip:
        return [], []
    probe = root
    while not os.path.exists(probe):
        parent = os.path.dirname(probe)
        if parent == probe:
            break
        probe = parent
    if not hasattr(os, "statvfs"):
        return [], ["当前平台不支持 os.statvfs，跳过空间和 inode 估算"]
    try:
        st = os.statvfs(probe)
    except OSError as exc:
        return ["无法读取磁盘剩余空间（%s）；确认空间足够后可加 --skip-space-check" % exc], []

    warnings = []
    block_size = st.f_frsize or st.f_bsize or 4096
    # 粗略估算：目录每个按 8 KiB，文件元数据每个按 1 KiB，另留 64 MiB 余量。
    # 实际占用取决于文件系统；该估算偏保守，但只用于提前拦截明显放不下的情况。
    estimate_bytes = plan["total_dirs"] * 8 * 1024 + plan["count"] * 1024 + 64 * 1024 * 1024
    available_bytes = st.f_bavail * block_size
    errors = []
    if available_bytes < estimate_bytes:
        errors.append(
            "可用数据空间约 %.2f GiB，估算至少需要 %.2f GiB（目录和元数据的粗略估算）"
            % (available_bytes / 1024 ** 3, estimate_bytes / 1024 ** 3)
        )

    if st.f_files and st.f_files > 0:
        free_inodes = st.f_favail if hasattr(st, "f_favail") else st.f_ffree
        needed_inodes = int(plan["total_entries"] * 1.05) + 16
        if free_inodes < needed_inodes:
            errors.append(
                "可用 inode 约 %d，需要至少 %d（文件 %d + 目录 %d，留 5%% 余量）"
                % (free_inodes, needed_inodes, plan["count"], plan["total_dirs"])
            )
    else:
        warnings.append("文件系统没有报告 inode 总数，无法提前检查 inode 是否够用")
    return errors, warnings


def make_leaf_path(root, plan, leaf):
    parts = leaf_directory_parts(plan["depth"], plan["fanout"], leaf)
    return os.path.join(root, *parts)


def open_new_file(path):
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
    for optional in ("O_NOFOLLOW", "O_CLOEXEC"):
        if hasattr(os, optional):
            flags |= getattr(os, optional)
    return os.open(path, flags, 0o644)


def create_sparse_file(path, size):
    """返回 'created' / 'skipped'；失败抛 OSError。"""
    try:
        fd = open_new_file(path)
    except FileExistsError:
        return "skipped"
    try:
        if size > 0:
            os.ftruncate(fd, size)
    except BaseException:
        try:
            os.close(fd)
        finally:
            try:
                os.unlink(path)
            except OSError:
                pass
        raise
    else:
        os.close(fd)
    return "created"


def worker_task(task):
    """子进程任务。返回计数字典；不抛异常，错误信息最多带回 3 条。"""
    kind = task["kind"]
    root = task["root"]
    plan = task["plan"]
    seed = plan["seed"]
    created = skipped = errors = 0
    error_samples = []

    def record_error(exc, where):
        nonlocal errors
        errors += 1
        if len(error_samples) < 3:
            error_samples.append("%s: %s" % (where, exc))

    if kind == "leaves":
        start_leaf = task["start_leaf"]
        end_leaf = task["end_leaf"]
        fpl = plan["files_per_leaf"]
        total_files = plan["structured_files"]
        for leaf in range(start_leaf, end_leaf):
            directory = make_leaf_path(root, plan, leaf)
            try:
                os.makedirs(directory, exist_ok=True)
            except OSError as exc:
                record_error(exc, directory)
                continue
            first = leaf * fpl
            last = min(first + fpl, total_files)
            for index in range(first, last):
                path = os.path.join(directory, file_name(index, seed))
                try:
                    result = create_sparse_file(path, sparse_size(index, seed))
                except OSError as exc:
                    record_error(exc, "file#%d" % index)
                    continue
                if result == "created":
                    created += 1
                else:
                    skipped += 1

    elif kind == "big":
        directory = os.path.join(root, "big-file-dir")
        try:
            os.makedirs(directory, exist_ok=True)
        except OSError as exc:
            record_error(exc, directory)
        else:
            offset = plan["structured_files"]
            for i in range(plan["big_files"]):
                # 序号偏移，保证与 structured 下的名称不依赖目录也能区分
                index = offset + i
                path = os.path.join(directory, file_name(index, seed))
                try:
                    result = create_sparse_file(path, sparse_size(index, seed))
                except OSError as exc:
                    record_error(exc, "big#%d" % i)
                    continue
                if result == "created":
                    created += 1
                else:
                    skipped += 1

    elif kind == "edge":
        directory = os.path.join(root, "edge-cases")
        try:
            os.makedirs(directory, exist_ok=True)
        except OSError as exc:
            record_error(exc, directory)
        else:
            offset = plan["structured_files"] + plan["big_files"]
            for i, name in enumerate(EDGE_NAMES[:plan["edge_files"]]):
                path = os.path.join(directory, name)
                try:
                    result = create_sparse_file(path, sparse_size(offset + i, seed))
                except OSError as exc:
                    record_error(exc, "edge-cases[%d]" % i)
                    continue
                if result == "created":
                    created += 1
                else:
                    skipped += 1

    else:
        record_error("未知任务类型 %r" % kind, "task")
        return {"created": 0, "skipped": 0, "errors": 1, "samples": error_samples}

    return {"created": created, "skipped": skipped, "errors": errors, "samples": error_samples}


def build_tasks(root, plan, workers):
    tasks = []
    leaves = plan["leaves"]
    if leaves:
        target = max(1, workers * 16)
        chunk = max(1, (leaves + target - 1) // target)
        start = 0
        while start < leaves:
            end = min(start + chunk, leaves)
            tasks.append({"kind": "leaves", "root": root, "plan": plan,
                          "start_leaf": start, "end_leaf": end})
            start = end
    if plan["big_files"]:
        tasks.append({"kind": "big", "root": root, "plan": plan})
    if plan["edge_files"]:
        tasks.append({"kind": "edge", "root": root, "plan": plan})
    return tasks


def fmt_count(n):
    return "{:,}".format(n)


def print_plan(root, plan, fs_type, marker_reason):
    print("语料根目录: %s" % root)
    print("文件系统类型: %s" % (fs_type or "未知（非 Linux 或无法读取挂载表）"))
    if marker_reason:
        print("已有标记: %s" % marker_reason)
    print("计划文件数: %s（普通结构 %s + 大目录 %s + 边界文件名 %s）" % (
        fmt_count(plan["count"]), fmt_count(plan["structured_files"]),
        fmt_count(plan["big_files"]), fmt_count(plan["edge_files"])))
    print("目录结构:   叶子目录 %s 个，每叶最多 %d 个文件，扇出 %d，深度 %d" % (
        fmt_count(plan["leaves"]), plan["files_per_leaf"], plan["fanout"], plan["depth"]))
    print("目录总数:   %s（含根目录、structured、big-file-dir、edge-cases）" % fmt_count(plan["total_dirs"]))
    print("预计条目:   %s（含标记文件）" % fmt_count(plan["total_entries"]))


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="生成用于文件名索引性能测试的合成语料（只写 --root 指定目录）。",
    )
    parser.add_argument("--root", required=True, help="语料写入目录；不能是系统目录、家目录或其父目录")
    parser.add_argument("--count", type=int, default=500000, help="要生成的文件总数，默认 500000")
    parser.add_argument("--workers", type=int, default=min(8, os.cpu_count() or 1),
                        help="并行写入进程数，默认 min(8, CPU 数)")
    parser.add_argument("--files-per-leaf", type=int, default=60, help="每个叶子目录的文件数，默认 60")
    parser.add_argument("--fanout", type=int, default=16, help="每层目录的分支数，默认 16")
    parser.add_argument("--depth", type=int, default=0, help="目录深度，默认 0 表示自动选择最小深度")
    parser.add_argument("--seed", type=int, default=20261216, help="名称和大小生成种子，默认 20261216")
    parser.add_argument("--no-big-dir", action="store_true", help="不生成单目录 2 万文件的大目录")
    parser.add_argument("--no-edge-cases", action="store_true", help="不生成特殊字符/大小写/Unicode 边界文件名")
    parser.add_argument("--dry-run", action="store_true", help="只预演，不写入（不加 --yes 时也是预演）")
    parser.add_argument("--yes", action="store_true", help="确认真正写入；不加时只做预演，不创建任何文件")
    parser.add_argument("--skip-space-check", action="store_true", help="跳过 inode 和剩余空间估算检查")
    parser.add_argument("--allow-unsupported-fs", action="store_true",
                        help="允许在非 ext4/xfs/btrfs 等本地文件系统上写入（结果可能不代表目标环境）")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)

    if args.dry_run and args.yes:
        print("错误: --dry-run 和 --yes 不能同时使用", file=sys.stderr)
        return 2

    try:
        plan = build_plan(
            args.count, args.files_per_leaf, args.fanout, args.depth, args.seed,
            not args.no_big_dir, not args.no_edge_cases,
        )
        root = validate_root(args.root, os.path.realpath(os.path.expanduser("~")))
        if args.workers < 1 or args.workers > 64:
            raise ValueError("--workers 取值范围为 1..64")
    except ValueError as exc:
        print("错误: %s" % exc, file=sys.stderr)
        return 2

    fs_type = filesystem_type(root)
    marker, marker_error = (None, None)
    if os.path.isdir(root):
        marker, marker_error = read_marker(root)
        if marker_error:
            print("错误: %s" % marker_error, file=sys.stderr)
            return 2

    config = config_for_marker(plan, not args.no_big_dir, not args.no_edge_cases)
    resume = False
    if marker is not None:
        if marker.get("format") != FORMAT_VERSION:
            print("错误: 已有标记文件版本不同，请换一个目录或手工清理旧语料", file=sys.stderr)
            return 2
        if marker.get("config") != config:
            print("错误: 该目录已由不同参数生成，拒绝混写。", file=sys.stderr)
            print("已有参数: %s" % json.dumps(marker.get("config"), ensure_ascii=False, sort_keys=True), file=sys.stderr)
            print("本次参数: %s" % json.dumps(config, ensure_ascii=False, sort_keys=True), file=sys.stderr)
            return 2
        resume = True
    elif os.path.isdir(root) and os.listdir(root):
        print("错误: 目录非空且没有本工具的标记文件，拒绝在未知目录中写入: %s" % root, file=sys.stderr)
        return 2

    print_plan(root, plan, fs_type, "检测到同一参数的历史语料，将跳过已存在的文件" if resume else None)

    supported_fs = {"ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs"}
    if fs_type and fs_type not in supported_fs:
        message = "文件系统类型是 %s，不是目标环境常见的 ext4/xfs/btrfs；数据只适合做功能验证，不代表真机性能" % fs_type
        if not args.allow_unsupported_fs and not args.yes:
            print("警告: %s（真正写入需要 --allow-unsupported-fs）" % message, file=sys.stderr)
        elif not args.allow_unsupported_fs:
            print("错误: %s；如仍要写入请加 --allow-unsupported-fs" % message, file=sys.stderr)
            return 2
        else:
            print("警告: %s" % message, file=sys.stderr)

    writable_error = check_writable_location(root)
    if writable_error:
        print("写权限检查失败: %s" % writable_error, file=sys.stderr)
        print("未写入任何文件。请换一个当前用户可写、且所在文件系统 inode 足够的目录。", file=sys.stderr)
        return 2

    space_errors, space_warnings = check_space(root, plan, args.skip_space_check)
    for warning in space_warnings:
        print("警告: %s" % warning, file=sys.stderr)
    if space_errors:
        for error in space_errors:
            print("空间检查失败: %s" % error, file=sys.stderr)
        print("未写入任何文件。确认文件系统空间充足后可加 --skip-space-check 跳过此估算。", file=sys.stderr)
        return 2

    if args.dry_run or not args.yes:
        print("\n这是预演，未创建任何目录或文件。确认无误后追加 --yes 开始写入。")
        if args.skip_space_check:
            print("注意: 已跳过空间和 inode 检查。")
        return 0

    try:
        os.makedirs(root, exist_ok=True)
        if not os.path.isdir(root) or os.path.islink(root):
            raise OSError("目标不是普通目录")
    except OSError as exc:
        print("错误: 无法创建语料目录 %s: %s" % (root, exc), file=sys.stderr)
        return 2

    if not resume:
        marker_path = os.path.join(root, MARKER_NAME)
        temp_path = "%s.tmp.%d" % (marker_path, os.getpid())
        marker_data = {
            "tool": "phase0-corpus",
            "format": FORMAT_VERSION,
            "config": config,
            "expected": plan,
            "created_at": time.strftime("%Y-%m-%dT%H:%M:%S%z"),
            "note": "empty/sparse files for filename benchmarks only; not real content",
        }
        try:
            with open(temp_path, "w", encoding="utf-8") as handle:
                json.dump(marker_data, handle, ensure_ascii=False, indent=2, sort_keys=True)
                handle.write("\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temp_path, marker_path)
        except OSError as exc:
            print("错误: 无法写入标记文件: %s" % exc, file=sys.stderr)
            try:
                os.unlink(temp_path)
            except OSError:
                pass
            return 2

    workers = min(args.workers, max(1, len(build_tasks(root, plan, args.workers))))
    tasks = build_tasks(root, plan, args.workers)
    total_created = total_skipped = total_errors = 0
    all_samples = []
    started = time.monotonic()
    last_print = 0.0

    def report(force=False):
        nonlocal last_print
        now = time.monotonic()
        if not force and now - last_print < 1.0:
            return
        last_print = now
        elapsed = max(now - started, 0.001)
        done = total_created + total_skipped
        rate = done / elapsed
        sys.stderr.write("\r进度: 新增 %s / 跳过 %s / 错误 %s，%.0f 个/秒，已用 %.0fs" % (
            fmt_count(total_created), fmt_count(total_skipped), fmt_count(total_errors),
            rate, elapsed))
        sys.stderr.flush()

    print("开始写入，进程数 %d，共 %d 个任务..." % (workers, len(tasks)))
    try:
        if workers == 1:
            for task in tasks:
                result = worker_task(task)
                total_created += result["created"]
                total_skipped += result["skipped"]
                total_errors += result["errors"]
                all_samples.extend(result["samples"])
                report()
        else:
            pool = multiprocessing.Pool(processes=workers)
            try:
                for result in pool.imap_unordered(worker_task, tasks, chunksize=1):
                    total_created += result["created"]
                    total_skipped += result["skipped"]
                    total_errors += result["errors"]
                    all_samples.extend(result["samples"])
                    report()
                pool.close()
                pool.join()
            except BaseException:
                pool.terminate()
                pool.join()
                raise
    except KeyboardInterrupt:
        report(True)
        sys.stderr.write("\n已中断；已写入的文件保留，重新运行同一命令可继续。\n")
        return 130

    elapsed = max(time.monotonic() - started, 0.001)
    report(True)
    sys.stderr.write("\n")
    print("完成: 新增 %s，跳过已存在 %s，错误 %s，耗时 %.1fs，平均 %s 个/秒" % (
        fmt_count(total_created), fmt_count(total_skipped), fmt_count(total_errors),
        elapsed, fmt_count(int((total_created + total_skipped) / elapsed))))
    if all_samples:
        print("错误样例（最多 3 条）:")
        for sample in all_samples[:3]:
            print("  - %s" % sample)
    if total_errors:
        print("存在错误，语料不完整；修复原因后可用同一命令续跑，或更换目录。", file=sys.stderr)
        return 1
    if (total_created + total_skipped) != plan["count"]:
        print("警告: 已处理文件数与计划不一致，语料不完整", file=sys.stderr)
        return 1
    if not resume and total_skipped:
        print("警告: 首次运行仍有 %s 个文件被跳过，通常说明文件系统上存在名称冲突（如不区分大小写）；语料不完整"
              % fmt_count(total_skipped), file=sys.stderr)
        return 1
    print("清理方式（确认路径无误后手动执行）: rm -rf -- %s" % json.dumps(root))
    print("注意: 这些是空文件或稀疏文件，只用于文件名和元数据基准，不包含可读取的内容。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
