#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""阶段 0 语料只读基准脚本。

对指定目录树依次测量三种操作：
  1. readdir：只遍历目录、读目录项，不对文件或目录做 stat；
  2. full-scan：遍历时对每个目录项做一次不跟随符号链接的 stat/statx，
     模拟初次建索引时获取名称之外元数据的开销；
  3. stat-dirs：先得到目录清单，再逐个 lstat 目录，
     模拟“定期对账”在没有任何变化时的固定成本。

脚本只读语料，不创建、不修改、不删除任何文件。需要 root 才能清空页缓存，
所以这里测到的是至少已经热过一次页缓存的数据；每个阶段跑多次，
第一次和后续运行的差异可以反映冷热缓存的大致影响。

用法：
  python3 bench_corpus.py --root ~/bench/everything-corpus-500k
  python3 bench_corpus.py --root ~/bench/everything-corpus-500k --runs 5
"""

import argparse
import os
import statistics
import sys
import time

for _stream in (sys.stdout, sys.stderr):
    if hasattr(_stream, "reconfigure"):
        try:
            _stream.reconfigure(encoding="utf-8", errors="backslashreplace")
        except (AttributeError, ValueError):
            pass


def walk_readdir(root, collect_dirs=False, stat_entries=False):
    """遍历 root。返回 (counts, dir_paths, errors)。

    stat_entries=False 时只用目录项自身携带的类型信息，不对条目做 stat；
    stat_entries=True 时对每个条目执行一次不跟随符号链接的 stat。
    """
    counts = {"files": 0, "dirs": 0, "symlinks": 0, "other": 0}
    dir_paths = [root] if collect_dirs else None
    errors = 0
    stack = [root]

    while stack:
        current = stack.pop()
        try:
            with os.scandir(current) as iterator:
                for entry in iterator:
                    try:
                        if stat_entries:
                            # 0. 触发一次不跟随符号链接的元数据读取
                            entry.stat(follow_symlinks=False)
                        if entry.is_symlink():
                            counts["symlinks"] += 1
                        elif entry.is_dir(follow_symlinks=False):
                            counts["dirs"] += 1
                            stack.append(entry.path)
                            if collect_dirs:
                                dir_paths.append(entry.path)
                        elif entry.is_file(follow_symlinks=False):
                            counts["files"] += 1
                        else:
                            counts["other"] += 1
                    except OSError:
                        errors += 1
        except OSError:
            errors += 1

    return counts, dir_paths, errors


def stat_directories(dir_paths):
    """对每个目录路径执行 lstat，返回 (成功数, 错误数, 耗时之外的调用方计时)。"""
    ok = 0
    errors = 0
    for path in dir_paths:
        try:
            os.lstat(path)
            ok += 1
        except OSError:
            errors += 1
    return ok, errors


def fmt_seconds(value):
    return "%.3fs" % value


def fmt_rate(count, seconds):
    if seconds <= 0:
        return "-"
    return "%s/s" % "{:,.0f}".format(count / seconds)


def print_runs(label, results):
    if label:
        print("%s:" % label)
    for index, (seconds, detail) in enumerate(results, 1):
        print("  第 %d 次: %s  %s  %s" % (index, fmt_seconds(seconds), detail[0], detail[1]))
    times = [item[0] for item in results]
    if len(times) >= 2:
        print("  最快 %s，中位数 %s，最慢 %s" % (
            fmt_seconds(min(times)), fmt_seconds(statistics.median(times)),
            fmt_seconds(max(times))))


def parse_args(argv):
    parser = argparse.ArgumentParser(
        description="只读测量语料目录的 readdir、全量 stat 和目录对账开销。",
    )
    parser.add_argument("--root", required=True, help="语料根目录，例如 ~/bench/everything-corpus-500k")
    parser.add_argument("--runs", type=int, default=3, help="每个阶段运行次数，默认 3，范围 1..20")
    parser.add_argument("--skip-full-scan", action="store_true", help="跳过“对每个条目 stat”的全量扫描阶段")
    parser.add_argument("--skip-stat-dirs", action="store_true", help="跳过“逐个目录 stat”的对账阶段")
    return parser.parse_args(argv)


def main(argv=None):
    args = parse_args(sys.argv[1:] if argv is None else argv)
    if args.runs < 1 or args.runs > 20:
        print("错误: --runs 取值范围为 1..20", file=sys.stderr)
        return 2
    root = os.path.abspath(os.path.expanduser(args.root))
    if not os.path.isdir(root) or os.path.islink(root):
        print("错误: --root 必须是普通目录: %s" % root, file=sys.stderr)
        return 2

    print("语料根目录: %s" % root)
    print("Python: %s" % sys.version.split()[0])
    print("说明: 不修改语料；不加 root 无法清空页缓存，结果反映热缓存或半热缓存。")
    print("")

    # 1. readdir：第一遍顺便收集目录清单，供 stat-dirs 阶段使用
    readdir_results = []
    dir_paths = None
    base_counts = None
    for index in range(args.runs):
        started = time.perf_counter()
        counts, collected, errors = walk_readdir(root, collect_dirs=True, stat_entries=False)
        elapsed = time.perf_counter() - started
        if collected is not None:
            dir_paths = collected
        if base_counts is None:
            base_counts = counts
        total = sum(counts.values())
        detail = (
            "条目 %s（文件 %s / 目录 %s / 符号链接 %s / 其他 %s，错误 %d）" % (
                "{:,}".format(total), "{:,}".format(counts["files"]),
                "{:,}".format(counts["dirs"]), "{:,}".format(counts["symlinks"]),
                "{:,}".format(counts["other"]), errors),
            fmt_rate(total, elapsed),
        )
        readdir_results.append((elapsed, detail))
    print_runs("1. readdir（不 stat 条目）", readdir_results)
    if base_counts is not None:
        total = sum(base_counts.values())
        print("  目录数（含根目录）: %s" % "{:,}".format(base_counts["dirs"] + 1))
        print("  平均条目速率（最快一次）: %s" % fmt_rate(
            total, min(item[0] for item in readdir_results)))
    print("")

    # 2. 全量扫描：readdir + 每个条目 stat
    if args.skip_full_scan:
        print("2. 全量扫描: 已跳过")
    else:
        full_results = []
        full_counts_ok = True
        for index in range(args.runs):
            started = time.perf_counter()
            counts, _, errors = walk_readdir(root, collect_dirs=False, stat_entries=True)
            elapsed = time.perf_counter() - started
            total = sum(counts.values())
            detail = (
                "条目 %s（错误 %d）" % ("{:,}".format(total), errors),
                fmt_rate(total, elapsed),
            )
            full_results.append((elapsed, detail))
            if base_counts is not None and counts != base_counts:
                full_counts_ok = False
        print_runs("2. 全量扫描（readdir + 每个条目 stat）", full_results)
        print("  平均条目速率（最快一次）: %s" % fmt_rate(
            sum(base_counts.values()), min(item[0] for item in full_results)))
        if not full_counts_ok:
            print("  警告: 全量扫描阶段的条目计数与 readdir 阶段不一致，请检查目录是否在测试期间发生变化")
    print("")

    # 3. 目录对账：逐个已知目录 lstat
    if args.skip_stat_dirs or dir_paths is None:
        print("3. 目录对账: 已跳过")
    else:
        print("3. 目录对账（对 %s 个目录逐个 stat）" % "{:,}".format(len(dir_paths)))
        sweep_results = []
        for index in range(args.runs):
            started = time.perf_counter()
            ok, errors = stat_directories(dir_paths)
            elapsed = time.perf_counter() - started
            detail = (
                "目录 %s（错误 %d）" % ("{:,}".format(ok), errors),
                fmt_rate(ok, elapsed),
            )
            sweep_results.append((elapsed, detail))
        print_runs("", sweep_results)
        print("  平均目录速率（最快一次）: %s" % fmt_rate(
            len(dir_paths), min(item[0] for item in sweep_results)))
    print("")
    print("基准结束，未修改任何语料文件。")
    return 0


if __name__ == "__main__":
    sys.exit(main())
