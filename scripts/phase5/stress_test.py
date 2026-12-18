#!/usr/bin/env python3
# 阶段 5 压测与浸泡脚本：生成合成语料，测量建索引/复用/查询/对账/内容扫描耗时与内存，
# 可选运行增量修改与浸泡循环。仅依赖 Python 3 标准库和 ksearchd/ksearchctl。

import argparse
import json
import os
import shutil
import signal
import statistics
import subprocess
import sys
import tempfile
import time


def fail(message):
    print("FAIL:", message, file=sys.stderr)
    sys.exit(1)


def run(cmd, timeout=120, check=True):
    started = time.perf_counter()
    proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, timeout=timeout)
    elapsed_ms = (time.perf_counter() - started) * 1000.0
    if check and proc.returncode != 0:
        raise RuntimeError("命令失败 (exit %d): %s\nstdout: %s\nstderr: %s" % (
            proc.returncode, " ".join(cmd), proc.stdout[-2000:], proc.stderr[-2000:]))
    return proc, elapsed_ms


class Daemon:
    def __init__(self, daemon, ctl, config, socket, log_path):
        self.daemon = daemon
        self.ctl_path = ctl
        self.config = config
        self.socket = socket
        self.log_path = log_path
        self.proc = None
        self.log_file = None

    def start(self, timeout=180):
        self.log_file = open(self.log_path, "a", encoding="utf-8")
        started = time.perf_counter()
        self.proc = subprocess.Popen(
            [self.daemon, "--config", self.config],
            stdout=self.log_file,
            stderr=subprocess.STDOUT,
        )
        deadline = time.time() + timeout
        while time.time() < deadline:
            if self.proc.poll() is not None:
                fail("守护进程提前退出 (exit %s)，日志: %s" % (self.proc.returncode, self.read_log()[-2000:]))
            proc, _ = run([self.ctl_path, "--socket", self.socket, "ping"], timeout=10, check=False)
            if proc.returncode == 0 and "PONG" in proc.stdout:
                return (time.perf_counter() - started)
            time.sleep(0.05)
        fail("守护进程 %s 秒内没有就绪，日志: %s" % (timeout, self.read_log()[-2000:]))

    def stop(self):
        if not self.proc:
            return 0.0
        started = time.perf_counter()
        run([self.ctl_path, "--socket", self.socket, "shutdown"], timeout=30, check=False)
        try:
            self.proc.wait(timeout=30)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        elapsed = time.perf_counter() - started
        if self.log_file:
            self.log_file.close()
            self.log_file = None
        self.proc = None
        return elapsed

    def read_log(self):
        try:
            with open(self.log_path, "r", encoding="utf-8", errors="replace") as handle:
                return handle.read()
        except OSError:
            return ""

    def ctl(self, args, timeout=120, check=True):
        return run([self.ctl_path, "--socket", self.socket] + args, timeout=timeout, check=check)

    def status(self):
        proc, _ = self.ctl(["status"], timeout=30)
        values = {}
        for line in proc.stdout.splitlines():
            if "=" in line:
                key, value = line.split("=", 1)
                values[key] = value
        return values

    def search_json(self, query, limit=50):
        proc, elapsed_ms = self.ctl(["--json", "search", query, "--limit", str(limit)], timeout=120)
        data = json.loads(proc.stdout)
        return data, elapsed_ms


def create_corpus(root, files, content_docs):
    level1 = 10
    level2 = 10
    dirs = []
    os.makedirs(root, exist_ok=True)
    per_dir = max(1, (files + level1 * level2 - 1) // (level1 * level2))
    created = 0
    for a in range(level1):
        for b in range(level2):
            if created >= files:
                break
            directory = os.path.join(root, "structured", "L1_%02d" % a, "L2_%02d" % b)
            os.makedirs(directory, exist_ok=True)
            dirs.append(directory)
            count = min(per_dir, files - created)
            for i in range(count):
                name = "doc_%02d_%02d_%06d_报告.txt" % (a, b, i)
                path = os.path.join(directory, name)
                with open(path, "wb"):
                    pass
                created += 1
                if created >= files:
                    break
    # 少量较大文件，便于排序/大小过滤测试
    big_dir = os.path.join(root, "big")
    os.makedirs(big_dir, exist_ok=True)
    for i in range(50):
        path = os.path.join(big_dir, "big_%03d_报告.pdf" % i)
        with open(path, "wb") as handle:
            handle.seek(1024 * 1024 - 1)
            handle.write(b"\0")
    content_root = os.path.join(root, "content")
    if content_docs > 0:
        os.makedirs(content_root, exist_ok=True)
        for i in range(content_docs):
            directory = os.path.join(content_root, "d%02d" % (i % 20))
            os.makedirs(directory, exist_ok=True)
            path = os.path.join(directory, "doc_%05d.txt" % i)
            text = ("文档 %d 年度预算报告 项目计划 annual report project plan 内容搜索测试。\n" % i) * 8
            if i % 10 == 0:
                text += " uniquekeyword%d\n" % i
            with open(path, "w", encoding="utf-8") as handle:
                handle.write(text)
    return created + 50 + content_docs, dirs


def process_tree_rss_kb(pid):
    pids = [pid]
    try:
        children = []
        task_dir = "/proc/%d/task" % pid
        if os.path.isdir(task_dir):
            for tid in os.listdir(task_dir):
                child_file = os.path.join(task_dir, tid, "children")
                try:
                    with open(child_file, "r") as handle:
                        for token in handle.read().split():
                            children.append(int(token))
                except OSError:
                    pass
        pids.extend(children)
    except OSError:
        pass
    total = 0
    details = {}
    for current in pids:
        try:
            with open("/proc/%d/status" % current, "r") as handle:
                for line in handle:
                    if line.startswith("VmRSS:"):
                        kb = int(line.split()[1])
                        total += kb
                        details[current] = kb
                        break
        except OSError:
            pass
    return total, details


def dir_size_bytes(directory):
    total = 0
    if not os.path.isdir(directory):
        return 0
    for base, _dirs, names in os.walk(directory):
        for name in names:
            try:
                total += os.path.getsize(os.path.join(base, name))
            except OSError:
                pass
    return total


def wait_content_ready(daemon, expected, timeout=180):
    deadline = time.time() + timeout
    while time.time() < deadline:
        proc, _ = daemon.ctl(["content-status"], timeout=30, check=False)
        values = {}
        for line in proc.stdout.splitlines():
            if "=" in line:
                key, value = line.split("=", 1)
                values[key] = value
        if (values.get("content_scanning") == "false"
                and int(values.get("content_scan_count", "0") or "0") >= 1
                and int(values.get("content_indexed", "0") or "0") >= expected):
            return values
        time.sleep(0.1)
    return None


def main():
    parser = argparse.ArgumentParser(description="ksearchd 阶段 5 压测/浸泡脚本")
    parser.add_argument("--daemon", required=True)
    parser.add_argument("--ctl", required=True)
    parser.add_argument("--files", type=int, default=100000, help="合成文件数量（不含 50 个 1MiB 大文件和内容文档）")
    parser.add_argument("--content-docs", type=int, default=0, help="内容目录中的 txt 文档数量")
    parser.add_argument("--soak-seconds", type=int, default=0, help="浸泡测试持续时间（秒）")
    parser.add_argument("--workdir", default="", help="工作目录；不指定时创建临时目录并自动清理")
    parser.add_argument("--keep", action="store_true", help="保留工作目录（指定 --workdir 时默认保留）")
    parser.add_argument("--report", default="", help="额外输出 JSON 报告的路径")
    parser.add_argument("--skip-generate", action="store_true", help="复用已存在的 corpus 目录")
    args = parser.parse_args()

    daemon_path = os.path.abspath(args.daemon)
    ctl_path = os.path.abspath(args.ctl)
    if not os.path.isfile(daemon_path) or not os.access(daemon_path, os.X_OK):
        fail("找不到可执行的 ksearchd: %s" % daemon_path)
    if not os.path.isfile(ctl_path) or not os.access(ctl_path, os.X_OK):
        fail("找不到可执行的 ksearchctl: %s" % ctl_path)

    created_workdir = False
    if args.workdir:
        workdir = os.path.abspath(args.workdir)
        keep = True
    else:
        workdir = tempfile.mkdtemp(prefix="ksearch-stress-")
        created_workdir = True
        keep = args.keep

    corpus = os.path.join(workdir, "corpus")
    data_dir = os.path.join(workdir, "data")
    socket_path = os.path.join(workdir, "daemon.sock")
    config_path = os.path.join(workdir, "stress.ini")
    log_path = os.path.join(workdir, "daemon.log")

    report = {
        "files_requested": args.files,
        "content_docs": args.content_docs,
        "soak_seconds": args.soak_seconds,
        "workdir": workdir,
    }

    try:
        report["generate_ms"] = 0.0
        if not args.skip_generate:
            if os.path.exists(corpus):
                shutil.rmtree(corpus)
            started = time.perf_counter()
            total_files, _ = create_corpus(corpus, args.files, args.content_docs)
            report["generate_ms"] = round((time.perf_counter() - started) * 1000.0, 1)
            report["corpus_files"] = total_files
        else:
            total_files = 0
            for _base, _dirs, names in os.walk(corpus):
                total_files += len(names)
            report["corpus_files"] = total_files

        if os.path.exists(data_dir):
            shutil.rmtree(data_dir)
        os.makedirs(data_dir, exist_ok=True)
        if os.path.exists(socket_path):
            os.unlink(socket_path)
        if os.path.exists(log_path):
            os.unlink(log_path)

        config_lines = [
            "[general]",
            "data_dir = %s" % data_dir,
            "socket = %s" % socket_path,
            "segment_size = 100000",
            "reindex_threshold = 5000000",
            "periodic_reindex_secs = 0",
            "reconcile_interval_secs = 0",
            "",
        ]
        if args.content_docs > 0:
            config_lines += [
                "[content]",
                "enabled = true",
                "dir = %s" % os.path.join(corpus, "content"),
                "max_file_size = 10485760",
                "max_index_bytes = 268435456",
                "parse_timeout_secs = 10",
                "scan_interval_secs = 0",
                "worker_memory_mb = 256",
                "types = txt",
                "",
            ]
        config_lines += [
            "[root]",
            "path = %s" % corpus,
            "",
        ]
        with open(config_path, "w", encoding="utf-8") as handle:
            handle.write("\n".join(config_lines))

        daemon = Daemon(daemon_path, ctl_path, config_path, socket_path, log_path)
        report["initial_build_ms"] = round(daemon.start(timeout=600) * 1000.0, 1)
        status = daemon.status()
        report["base_files"] = int(status.get("base_files", "0") or "0")
        report["base_segments"] = int(status.get("base_segments", "0") or "0")
        report["index_bytes"] = dir_size_bytes(data_dir)
        rss_kb, rss_detail = process_tree_rss_kb(daemon.proc.pid)
        report["rss_kb_after_build"] = rss_kb
        report["rss_detail_kb_after_build"] = rss_detail
        if report["base_files"] != report["corpus_files"]:
            fail("base_files=%s 与语料文件数 %s 不一致" % (report["base_files"], report["corpus_files"]))

        if args.content_docs > 0:
            started = time.perf_counter()
            content_status = wait_content_ready(daemon, args.content_docs, timeout=300)
            if content_status is None:
                fail("内容索引未在超时内完成")
            report["content_scan_ms"] = round((time.perf_counter() - started) * 1000.0, 1)
            report["content_indexed"] = int(content_status.get("content_indexed", "0") or "0")
            report["content_used_bytes"] = int(content_status.get("content_used_bytes", "0") or "0")

        queries = [
            "报告",
            "doc_",
            "type:file 报告 !草稿",
            "ext:pdf sort:size order:desc",
            "regex:\"^doc_.*\\\\.txt$\"",
        ]
        if args.content_docs > 0:
            queries += ["content:预算", "content:\"annual report\""]
        report["queries"] = []
        for query in queries:
            timings = []
            count = 0
            for _ in range(3):
                data, elapsed_ms = daemon.search_json(query, limit=50)
                timings.append(elapsed_ms)
                count = data.get("count", 0)
                if query.startswith("content:") and count == 0:
                    fail("内容查询没有命中: %s" % query)
            report["queries"].append({
                "query": query,
                "median_ms": round(statistics.median(timings), 2),
                "min_ms": round(min(timings), 2),
                "count": count,
            })

        # 重启快照复用
        daemon.stop()
        report["restart_reuse_ms"] = round(daemon.start(timeout=600) * 1000.0, 1)
        status_after = daemon.status()
        report["base_files_after_restart"] = int(status_after.get("base_files", "0") or "0")
        report["rss_kb_after_restart"] = process_tree_rss_kb(daemon.proc.pid)[0]
        report["reused_snapshot"] = "reusing snapshot" in daemon.read_log()
        if not report["reused_snapshot"]:
            fail("重启后没有复用快照")

        # 增量新增、refresh 对账并验证
        new_files = []
        for i in range(100):
            path = os.path.join(corpus, "structured", "L1_00", "L2_00", "incremental_new_%03d.txt" % i)
            with open(path, "wb"):
                pass
            new_files.append(path)
        _, refresh_ms = daemon.ctl(["refresh"], timeout=120)
        report["refresh_ms"] = round(refresh_ms, 2)
        data, search_ms = daemon.search_json("incremental_new_099", limit=5)
        report["incremental_search_ms"] = round(search_ms, 2)
        if data.get("count", 0) < 1:
            fail("refresh 后新增文件没有进入索引")
        for path in new_files[:50]:
            os.unlink(path)
        daemon.ctl(["refresh"], timeout=120)
        data, _ = daemon.search_json("incremental_new_000", limit=5)
        if data.get("count", 0) != 0:
            fail("删除文件并 refresh 后仍能被搜索到")
        report["rss_kb_after_incremental"] = process_tree_rss_kb(daemon.proc.pid)[0]

        # 事件驱动内容增量（如启用内容）
        if args.content_docs > 0:
            content_marker = os.path.join(corpus, "content", "soak_new.txt")
            started = time.perf_counter()
            with open(content_marker, "w", encoding="utf-8") as handle:
                handle.write("soakeventmarker 预算 项目计划\n")
            deadline = time.time() + 10
            event_ok = False
            while time.time() < deadline:
                proc, _ = daemon.ctl(["--json", "content", "soakeventmarker"], timeout=30, check=False)
                if proc.returncode == 0 and "soak_new.txt" in proc.stdout:
                    event_ok = True
                    break
                time.sleep(0.1)
            report["content_event_ms"] = round((time.perf_counter() - started) * 1000.0, 1)
            report["content_event_ok"] = event_ok
            if not event_ok:
                fail("内容事件增量没有生效")

        # 浸泡循环：持续新增/删除/查询并观察 RSS 与存活
        soak_samples = []
        if args.soak_seconds > 0:
            deadline = time.time() + args.soak_seconds
            iteration = 0
            while time.time() < deadline:
                iteration += 1
                extra = os.path.join(corpus, "soak_%04d.txt" % (iteration % 50))
                with open(extra, "wb"):
                    pass
                data, _ = daemon.search_json("soak_%04d" % (iteration % 50), limit=5)
                if data.get("count", 0) < 1:
                    fail("浸泡循环中新增文件无法搜索")
                if iteration % 10 == 0:
                    try:
                        os.unlink(extra)
                    except OSError:
                        pass
                if iteration % 5 == 0:
                    daemon.ctl(["refresh"], timeout=120)
                    rss = process_tree_rss_kb(daemon.proc.pid)[0]
                    soak_samples.append(rss)
                    if daemon.proc.poll() is not None:
                        fail("浸泡循环中守护进程退出")
                time.sleep(0.1)
            report["soak_iterations"] = iteration
            report["soak_rss_kb_samples"] = soak_samples
            if soak_samples:
                report["soak_rss_kb_start"] = soak_samples[0]
                report["soak_rss_kb_end"] = soak_samples[-1]
                report["soak_rss_kb_max"] = max(soak_samples)

        report["shutdown_ms"] = round(daemon.stop() * 1000.0, 1)
        report["ok"] = True

        print("==== 压测报告 ====")
        print("工作目录: %s" % workdir)
        print("语料文件: %d，生成耗时: %.1f ms" % (report["corpus_files"], report["generate_ms"]))
        print("首次构建索引: %.1f ms，base_files=%d，segments=%d，索引体积=%d 字节，RSS=%d KiB" % (
            report["initial_build_ms"], report["base_files"], report["base_segments"],
            report["index_bytes"], report["rss_kb_after_build"]))
        if args.content_docs > 0:
            print("内容扫描: %.1f ms，content_indexed=%d，内容占用=%d 字节" % (
                report["content_scan_ms"], report["content_indexed"], report["content_used_bytes"]))
        for item in report["queries"]:
            print("查询 %-32s 中位 %.2f ms（%d 条）" % (item["query"], item["median_ms"], item["count"]))
        print("重启复用快照: %.1f ms，reused=%s，RSS=%d KiB" % (
            report["restart_reuse_ms"], report["reused_snapshot"], report["rss_kb_after_restart"]))
        print("refresh 对账: %.2f ms，新增搜索: %.2f ms，增量后 RSS=%d KiB" % (
            report["refresh_ms"], report["incremental_search_ms"], report["rss_kb_after_incremental"]))
        if args.content_docs > 0:
            print("内容事件增量: %.1f ms，成功=%s" % (report["content_event_ms"], report["content_event_ok"]))
        if args.soak_seconds > 0:
            print("浸泡 %d 秒，迭代 %d 次，RSS 样本=%s KiB" % (
                args.soak_seconds, report.get("soak_iterations", 0), soak_samples))
        print("关闭耗时: %.1f ms" % report["shutdown_ms"])
        if args.report:
            with open(args.report, "w", encoding="utf-8") as handle:
                json.dump(report, handle, ensure_ascii=False, indent=2)
            print("JSON 报告: %s" % args.report)
    finally:
        if created_workdir and not keep:
            shutil.rmtree(workdir, ignore_errors=True)


if __name__ == "__main__":
    main()
