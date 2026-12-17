# ksearchd：文件搜索守护进程（阶段 1c）

每用户运行的 `ksearchd` 守护进程 + `ksearchctl` 客户端。在阶段 1b（快照复用、目录对账）之上，这一版增加了：

- **查询语法与过滤**：布尔（空格 AND、`|` OR、`!` NOT、括号）、引号短语、通配符 `*` `?`，以及 `ext:`、`type:`、`size:`、`dm:`、`path:` 过滤；
- **目录作为搜索结果**：基础快照里的目录和运行期间新建的目录都能被搜到；
- **Unicode 小写折叠**：有效 UTF-8 文件名不再只折叠 ASCII。

## 查询语法

在 `ksearchctl search`、界面搜索框或协议 `SEARCH` 中使用：

| 写法 | 含义 |
|---|---|
| `报告` | 文件名包含“报告”（大小写不敏感） |
| `报告 预算` | 两个条件同时满足（隐式 AND） |
| `报告 \| 方案` | 满足任意一个（OR） |
| `报告 !草稿` | 满足“报告”且文件名不包含“草稿” |
| `(报告 \| 方案) !草稿` | 括号分组 |
| `"alpha beta"` | 引号内按完整子串匹配，空格不再拆成 AND |
| `rep*.txt`、`re?ort` | 未加引号时 `*` 匹配任意字符、`?` 匹配单个字符 |
| `ext:pdf,docx` | 扩展名是 pdf 或 docx（目录不参与扩展名过滤） |
| `type:file,dir` | 只搜文件 / 只搜目录 / 两者都搜 |
| `size:>10m` | 文件大小大于 10 MiB；支持 `>`、`>=`、`<`、`<=`、`=`，单位 b/k/m/g（1024 进制） |
| `dm:>=2026-01-01` | 修改日期不早于 2026-01-01（按 UTC 日期比较；只对文件有效） |
| `path:项目` | 相对 root 的路径包含“项目” |
| `regex:"^报告.*\.pdf$"` | 文件名匹配正则（默认区分大小写，可写 `(?i)`；含 `| ! ( )` 或空格时请加双引号） |
| `sort:size order:desc` | 排序字段 name/path/size/dm/type，顺序 asc/desc（默认 asc）；不写 `sort:` 时文件和目录交替按路径给出 |

说明：

- `|`、`!`、`(`、`)` 是运算符，过滤器多个取值用逗号（如 `ext:pdf,docx`）；查询里的双引号必须成对；
- 单个普通字面量词（不含上述语法字符）走索引的快速子串查询路径；含布尔/通配符/过滤器的复杂表达式会遍历基础快照条目并求值，结果和 limit 正确，但比简单查询慢；
- 结果同时可能包含文件和目录时，两类结果分别收集（各最多 limit 条）、按路径排序后交替合并，避免目录把上限占满导致文件不显示；想只看一类请用 `type:file` / `type:dir`；
- 大小写折叠对有效 UTF-8 先做 **NFKC** 规范化再 `to_lowercase`（全角/半角、NFC/NFD 等价），仍不处理 `ß→ss` 这类完整 casefold 特例；
- 排序时最多收集每类 50,000 个候选再排序（`limit` 更大时以 `limit` 为准），匹配数超过这个上限时排序结果只是候选集内的前 N 条；目录仍没有大小/时间元数据。

## 增量与对账（阶段 1b 已有）

- 启动复用 `base-<gen>.kidx` + `dirs-<gen>.state`，只 stat 全部已知目录，只重读 mtime/ctime 变化的目录；没有可用快照时回退全量构建；
- inotify 事件更新路径覆盖层，覆盖层可同时记录文件和目录；
- 周期目录对账（`--reconcile-interval-secs`，默认 60 秒）；
- 队列溢出、覆盖层达到阈值、手动 `REINDEX`、可选定时重建会生成新 generation 快照并清理旧文件；
- 数据目录在 root 内时自动排除。

**索引格式版本已升到 4**：之前版本生成的基础快照会被新二进制视为不兼容，首次启动会自动重新全量构建一次，不需要手工删除。

## 配置文件与多根目录

`ksearchd` 支持 INI 风格配置文件和多个根目录。模板见 `config.example.ini`，默认位置是 `~/.config/kylin-search/config.ini`：

```ini
[general]
data_dir = ~/.local/share/kylin-search
socket = /tmp/ksearchd.sock
segment_size = 100000
reindex_threshold = 20000
periodic_reindex_secs = 0
reconcile_interval_secs = 60
exclude = .cache
exclude = .local/share/Trash
exclude = /mnt/backup

[root]
path = ~/Documents

[root]
path = /data/work
```

规则：

- 启动时显式传 `--config <文件>` 就用该配置；不传 `--root` 且默认配置文件存在时自动使用它；传 `--root` 则保持原来的单根行为；
- `--config` 和 `--root` 不能同时使用；`--data-dir`、`--socket`、`--segment-size`、`--reindex-threshold`、`--periodic-reindex-secs`、`--reconcile-interval-secs` 命令行参数会覆盖配置文件里的同名项；
- `[root]` 可重复，至少一个；根目录不能相同或互相包含；
- `exclude` 可重复：绝对路径直接排除；相对路径按每个根目录解析，例如 `.cache` 表示每个根下的 `.cache`（只匹配这一层路径，不是任意深度的同名目录；需要排除深层目录请写绝对路径）；
- 数据目录如果位于某个根目录内，会自动加入排除列表；根目录不能位于数据目录内部；
- 快照元数据 `snapshot-<gen>.meta` 记录根目录列表和排除规则。启动时只有元数据与当前配置一致才复用快照；改了根目录或 exclude 会自动全量重建；
- 多根时基础快照按根分开存：`base-<gen>-<i>.kidx` / `dirs-<gen>-<i>.state`（单根仍用 `base-<gen>.kidx`）；查询会合并所有根的结果；`status` 除总计数外还输出 `roots=N` 和 `root[i].path/base_files/base_segments/base_path`。

## 守护进程自启与单实例

- `ksearchd <原有参数> --install-autostart`：把当前可执行文件路径和原有参数（如 `--config`）写入用户级 `~/.config/autostart/ksearchd.desktop`，登录后自动在后台启动守护进程；不会写系统目录，不需要 root；
- `ksearchd --uninstall-autostart`：删除该自启动项；
- 守护进程启动时会在数据目录对 `ksearchd.lock` 加 `flock` 排他锁；同一个数据目录不能同时运行或启动两个守护进程，第二个会立即报错退出。界面自动拉起、用户级自启和手动启动同时发生时，由这把锁保证只有一个进程真正建索引。

## 已知边界

- 停机期间原地修改文件内容不会改变父目录 mtime，目录对账发现不了；运行期间由 inotify 的 CLOSE_WRITE/ATTRIB 覆盖；
- 覆盖层不落盘，异常退出后靠“快照 + 启动对账”恢复；
- watch 添加失败只记日志，不会在之后的 REINDEX 中自动补挂；
- 单 root；没有内容搜索；复杂查询一次性扫描，没有并行化；
- 目录大小/修改时间未存储，界面显示为“目录”和“-”。

## 协议和客户端

Unix socket 行协议：

- `QUERY <mode> <limit> <threads> <hex-pattern>`：旧的文件名快速查询（文件结果，保留兼容）；
- `SEARCH <limit> <threads> <hex-query>`：新查询语法，返回 `HIT <file|dir> <size> <mtime_ns> <b|d> <hex-path>`；
- `STATUS`、`REINDEX`、`PING`、`SHUTDOWN`。

socket 权限 0600；路径和查询文本用十六进制编码。

## 构建与测试

需要 Rust 1.63 及以上，无第三方 crate 依赖。

```bash
cd source
cargo test
cargo build --release
```

Linux 端到端测试（都在 `mktemp -d` 临时目录里操作）：

```bash
bash tests/smoke_linux.sh                 # 阶段 1a 回归
bash tests/snapshot_reconcile_linux.sh    # 快照复用 + 目录对账回归
bash tests/query_search_linux.sh          # 查询语法、目录结果、Unicode、动态目录
bash tests/multiroot_config_linux.sh      # 配置文件、多根目录、exclude、快照匹配
```

## 麒麟上的用法

```bash
./ksearchd --root ~/bench/everything-corpus-500k \
    --data-dir ~/bench/ksearch-daemon-data \
    --socket /tmp/ksearchd-500k.sock &

./ksearchctl --socket /tmp/ksearchd-500k.sock search 'type:file 报告 !草稿' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'type:dir 报告' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'ext:pdf size:>1m' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'äpfel' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock shutdown
```

`search` 结果每行五列：类型（file/dir）、来源（base/delta）、大小、修改时间、路径；总数打印在 stderr。

## 源码结构

- `src/index.rs`：分段索引引擎（Unicode 折叠、mmap 查询、目录/文件枚举）。
- `src/query.rs`：查询解析与求值。
- `src/dirstate.rs`：目录时间状态文件。
- `src/engine.rs`：基础快照 + 覆盖层、`search`、目录对账、后台重建。
- `src/inotify.rs`：inotify 监听、目录对账驱动。
- `src/protocol.rs`：十六进制与单行消息。
- `src/bin/ksearchd.rs`、`src/bin/ksearchctl.rs`：守护进程与客户端。
- `tests/*.sh`：三套端到端回归测试。
