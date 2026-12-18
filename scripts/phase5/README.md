# 阶段 5：压测与故障演练脚本

本目录提供发布加固阶段使用的压测/浸泡脚本。故障演练脚本在守护进程测试目录：

- `../phase1/ksearch/tests/phase5_fault_drill_linux.sh`（实际路径 `phase1/ksearch/tests/phase5_fault_drill_linux.sh`）。

## 压测与浸泡：`stress_test.py`

依赖 Python 3 标准库和 `ksearchd` / `ksearchctl`。脚本会在临时或指定目录生成合成语料，测量：

- 语料生成耗时；
- 首次全量建索引耗时、`base_files`/段数、索引磁盘占用、daemon + 内容 worker RSS；
- 常用查询（简单词、前缀、布尔过滤、排序、正则、内容过滤/内容短语）中位延迟和结果数；
- 停止后重启复用快照耗时与 RSS；
- 增量新增/删除 + `refresh` 对账耗时及结果校验；
- 内容事件驱动增量延迟（启用内容时）；
- 浸泡循环中持续新增/删除/查询/对账，采样 RSS 并确认进程存活；
- 正常关闭耗时。

用法：

```bash
python3 scripts/phase5/stress_test.py \
  --daemon ./ksearchd --ctl ./ksearchctl \
  --files 500000 --content-docs 1000 \
  --soak-seconds 10 \
  --workdir /tmp/ksearch-stress-500k \
  --report /tmp/ksearch-stress-500k.json
```

- `--files`：普通合成文件数量（另加 50 个 1 MiB 大文件）；
- `--content-docs`：内容目录中的合成 txt 数量（0 表示不启用 `[content]`）；
- `--soak-seconds`：浸泡时长，0 表示只做一次完整压测（默认 0）；
- `--workdir`：指定时不再生成临时目录，也不自动删除（便于复测/检查日志）；不指定时创建临时目录，默认结束后删除（`--keep` 保留）；
- 不传 `--skip-generate` 时会重建 `<workdir>/corpus`；传 `--skip-generate` 可复用已有语料；
- `--report` 输出 JSON 报告。

注意：50 万文件合成语料建议至少预留 1–2 GiB 磁盘空间；500 万规模请按实际文件系统 inode/空间配额评估，建议单独的数据盘并分多次运行。脚本只操作 `workdir` 内文件，不访问真实用户目录。

## 故障演练：`phase5_fault_drill_linux.sh`

把 `ksearchd`、`ksearchctl` 放在同一目录，`tests/` 放在该目录下：

```bash
bash tests/phase5_fault_drill_linux.sh
```

覆盖：

1. `ksearchctl doctor` 文本/JSON 摘要，并检查不泄露根目录路径和文件名；
2. `content-reset` 清空内容索引并自动重扫；
3. 损坏 `content/index.bin` 后重启自动记录日志并重建；
4. 损坏 `base-1.kidx` 后回退全量重建，内容索引保持可用；
5. `kill -9` 守护进程、停机期间修改文件、重启后快照复用 + 启动对账补齐文件名/内容索引。

所有操作都在 `mktemp -d` 临时目录内完成。更长的浸泡和 500 万级规模请用 `stress_test.py` 在隔离目录/虚拟机上运行。
