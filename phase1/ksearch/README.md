# 阶段 1b：守护进程、增量索引、快照复用与目录对账

每用户运行的 `ksearchd` 守护进程 + 命令行客户端 `ksearchctl`。在阶段 1a（基础快照 + inotify 增量覆盖层）之上增加了：

- 启动时复用上次的 `base-<gen>.kidx` + `dirs-<gen>.state`，不再每次全量扫描；
- 启动对账和周期目录 mtime 对账，补齐守护进程停机期间或 inotify 漏掉的变化；
- 对账只把真正新增/变化的名字写进覆盖层，未变化的大目录文件不会重复进增量层。

## 实现了什么

- **基础快照**：全量扫描生成分段索引（mmap 查询），同时在扫描前采集每个目录的路径和 mtime/ctime，写成 `dirs-<gen>.state`。快照文件：
  - `base-<gen>.kidx`：基础索引；
  - `dirs-<gen>.state`：目录路径 + mtime/ctime（magic `KSDIR001`，带版本号）；
  - 空目录时没有 base 文件，写 `empty-<gen>.marker` 表示这是一个合法的空快照。
- **启动**：
  - 有完整快照：直接 mmap 加载 base，读取目录时间表，给目录挂 inotify watch，然后执行一次**启动对账**，只 stat 已知目录、只重读 mtime/ctime 变了的目录；停机期间的新增、删除、改名、整目录移动都会被补进覆盖层；
  - 没有快照或快照损坏/版本不匹配：回退到全量构建，生成 generation=1 快照。
- **运行期间增量**：inotify 事件更新路径覆盖层（阶段 1a 已有能力）；新建/改名目录时递归扫描并挂 watch；删除目录时前缀删除并摘 watch；新目录加入目录时间表。
- **周期对账**：`--reconcile-interval-secs`（默认 60，0 关闭）在 watcher 线程里周期性执行与启动对账相同的逻辑：
  - 先 stat 全部已知目录，时间没变的目录完全不读；
  - 只对变化的目录 readdir，与“基础快照里该目录的直接子文件 + 覆盖层里该目录的已知名字”做差集；
  - 新目录递归扫描并挂 watch；消失的目录发前缀删除并摘 watch；
  - 未变化的 base 文件不会被重新写进覆盖层；只有新名字、或被覆盖层改过的名字才 upsert。
- **重建**：inotify 队列溢出、覆盖层达到 `--reindex-threshold`（默认 20000）、`ksearchctl reindex` 或 `--periodic-reindex-secs` 触发后台全量重建；新快照生成新 generation 的 base + dirs 文件，旧快照继续服务直到切换完成，切换时保留扫描期间的新事件（按 seq cutoff 裁剪），并清理旧 generation 文件。
- **数据目录隔离**：数据目录在 root 内时，扫描、对账和 watch 全部排除它，避免索引文件触发自身事件。
- **协议和客户端**：Unix socket 行协议，`QUERY`/`STATUS`/`REINDEX`/`PING`/`SHUTDOWN`；路径和查询文本十六进制编码；socket 权限 0600；客户端支持选项写在查询文本之后。

## 尚未实现 / 已知边界

- 只索引普通文件，目录本身不能作为搜索结果；
- 大小写折叠只处理 ASCII；没有 Unicode 规范化/完整 casefold；
- **停机期间原地修改文件内容**不会改变父目录 mtime，因此目录对账发现不了这种情况（运行期间由 inotify 的 CLOSE_WRITE/ATTRIB 覆盖）；文件名搜索不受影响，但大小/时间筛选的元数据在重启后可能偏旧；
- 增量覆盖层没有写入磁盘：进程异常退出后，下次启动靠“快照 + 启动对账”恢复，不重放事件日志；
- watch 添加失败只记日志，不会在之后的 REINDEX 中自动补挂；
- 只有一个 root；没有查询语法（布尔/正则/筛选/排序）、内容搜索和界面；
- 目录改名/删除依赖前缀删除或子树重扫，超大目录改名代价高；
- 启动对账需要 stat 全部已知目录，成本随目录数线性增长（500k 语料 8,806 个目录，阶段 0 实测纯 stat 约 0.045 秒）。

## 如何避免改坏已有功能

分层的自动化测试门禁，每次改动都必须全部通过：

1. **跨平台单元测试**（`cargo test`，当前 11 个）：索引构建/查询、覆盖层覆盖与裁剪、协议编解码、目录状态文件、快照往返、离线目录对账（新增、删除、改名、新目录树）、未变化文件不重复写覆盖层；
2. **原有冒烟脚本** `tests/smoke_linux.sh`：保持不改，覆盖阶段 1a 已有的启动、初始查询、文件新建/改名/删除、目录新建/改名/删除、数据目录排除、手动重建、关闭。新增功能如果破坏旧路径，它会直接失败；
3. **新增端到端脚本** `tests/snapshot_reconcile_linux.sh`：首次构建 → 停机修改 → 复用快照启动 → 启动对账 → 周期对账 → 重建 → 再次复用快照；
4. **Linux 容器实测**：在真正的 Linux 内核上跑上述两个脚本和 10 万文件启动/对账测试，避免只在 Windows 上通过；
5. **目标机验收**：每个阶段交付前在麒麟真机上用 500k 语料复测；
6. **格式版本和回退**：目录状态文件带魔术和版本号；快照缺失、损坏或版本不匹配时直接回退到全量构建，不会加载半成品；
7. **修过的 bug 固化为测试**：例如“查询选项写在文本之后”的客户端解析问题加入了 `smoke_linux.sh`；“大目录对账不应把未变文件塞进覆盖层”加入了单元测试断言。

测试不能证明不存在任何回归，只保证已写进测试的行为不被改坏；新发现的问题会先补一个失败的测试，再修复。

## 构建与测试

需要 Rust 1.63 及以上，无第三方 crate 依赖。

```bash
cd source
cargo test
cargo build --release
```

Linux 上运行两个端到端脚本（都在 `mktemp -d` 临时目录里操作，不访问真实用户数据）：

```bash
bash tests/smoke_linux.sh
bash tests/snapshot_reconcile_linux.sh
```

## 麒麟上运行

压缩包里的 `ksearchd` / `ksearchctl` 是静态链接的 Linux x86_64 可执行文件。

```bash
cd kylin-search-phase1
bash tests/smoke_linux.sh
bash tests/snapshot_reconcile_linux.sh
```

对 500k 语料启动（数据目录不能在语料目录里，socket 路径要短）：

```bash
./ksearchd \
    --root ~/bench/everything-corpus-500k \
    --data-dir ~/bench/ksearch-daemon-data \
    --socket /tmp/ksearchd-500k.sock \
    --reconcile-interval-secs 60
```

另开终端：

```bash
./ksearchctl --socket /tmp/ksearchd-500k.sock status
./ksearchctl --socket /tmp/ksearchd-500k.sock query "报告" --mode substring --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock shutdown
```

**验证快照复用**：第一次启动是全量构建；关闭后创建/删除几个文件再启动，启动日志应出现 `reusing snapshot generation=1`，`status` 中 `generation` 不变、`base_files` 不变，但新建/删除的文件查询结果正确；再执行 `reindex` 后 `generation=2`、`overlay_entries=0`；之后重启应出现 `reusing snapshot generation=2`。

## 容器里的验证结果

- 11 个单元测试全部通过；
- `tests/smoke_linux.sh` 与 `tests/snapshot_reconcile_linux.sh` 全部 PASS；
- 10 万文件、1,764 个目录：
  - 首次启动全量构建：1.30 秒；
  - 复用快照并做启动对账：**0.108 秒**；
  - 停机期间新建 1 个文件、删除大目录里 1 个文件，重启后 `overlay_entries=2`（只记录了这两个变化，没有把大目录剩余 4,999 个未变文件写进覆盖层），查询结果正确。

这些是容器数字，目标机上的耗时还需要实测。

## 源码结构

- `src/index.rs`：分段索引引擎（构建、mmap 查询、按目录取子项）。
- `src/dirstate.rs`：目录时间状态文件的构建/加载（路径 + mtime/ctime）。
- `src/engine.rs`：`Engine`/`Overlay`/`Shared`，快照读写与选择、目录对账计划、后台重建。
- `src/inotify.rs`：inotify 监听、watch 映射、事件处理、启动/周期对账驱动。
- `src/protocol.rs`：十六进制编解码和单行消息处理。
- `src/bin/ksearchd.rs`：守护进程启动、socket 服务与协议处理。
- `src/bin/ksearchctl.rs`：命令行客户端。
- `tests/smoke_linux.sh`、`tests/snapshot_reconcile_linux.sh`：端到端测试。
