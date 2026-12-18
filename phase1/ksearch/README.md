# ksearchd：文件搜索守护进程（阶段 4）

每用户运行的 `ksearchd` 守护进程 + `ksearchctl` 客户端。阶段 4 在阶段 1~3 之上增加了选择性**内容搜索**：独立解析 worker 进程、中文二元组/拉丁词位置倒排、解析错误与配额记录、内容覆盖范围提示。阶段 3（v0.4.0）已有的能力保持兼容：

- **CLI 稳定 JSON 契约**：`ksearchctl --json ...`（`schema_version=1`），覆盖搜索、状态、索引控制、EFU、保存搜索、内容检索和目录管理；
- **HTTP JSON 接口**：默认关闭，只监听回环地址；非回环必须显式 `--http-allow-remote` 并提供 Bearer 令牌；
- **暂停/恢复/刷新**：`pause`、`resume`、同步的目录对账 `refresh`（同时触发异步内容重扫）；
- **EFU 导入导出**：导入的列表作为独立的非扫描索引并持久化到数据目录，可搜索、可卸载、可导出；
- **保存的搜索（收藏/筛选器）**：CLI 与界面共享 `~/.config/kylin-search/saved.tsv`；
- **索引目录管理**：`roots list/add/remove` 查看运行时根目录、编辑配置文件；
- 原有功能保持不变：查询语法与过滤、目录结果、正则/排序、NFKC 折叠、快照复用、目录对账、多根目录、自启与单实例锁。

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
| `content:预算`、`content:"annual report"` | 内容索引过滤：文件正文包含关键词/短语（需启用 `[content]`；中文按相邻二元组、拉丁文字按词，短语按位置连续验证） |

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

## 内容搜索（阶段 4）

内容搜索是独立子系统，默认关闭；不启用时没有内容线程、没有 worker、不会创建 `data_dir/content/`（零额外占用）。

### 配置

```ini
[content]
enabled = true
dir = ~/Documents
dir = /data/work/docs
max_file_size = 10485760
max_index_bytes = 268435456
parse_timeout_secs = 10
scan_interval_secs = 60
worker_memory_mb = 256
workers = 2
worker_nice = 10
throttle_ms = 0
types = txt,md,html,htm,docx,xlsx,pptx,odt,ods,odp,pdf
```

- `dir` 可重复；启动时必须存在，会 canonicalize；内容目录建议位于普通 `[root]` 内，这样 `content:` 筛选可以和文件名搜索自然合并（不在 root 内时启动会警告，仍可用 `content` 命令单独查询内容索引）；
- `types` 不写时默认支持上表全部类型；写未知/首期不支持类型会在启动时报错；
- `max_file_size` 是单文件大小上限（默认 10 MiB）；`max_index_bytes` 是内容索引配额（默认 256 MiB，0 表示不限制，超配额的文件记为跳过）；`scan_interval_secs` 为 0 时只在启动和手动 `content-reindex`/`refresh` 时扫描；
- `workers` 控制并行解析 worker 数（默认 2，1..16）；`worker_nice` 在 Linux 下降低解析进程 CPU 优先级（默认 10）；`throttle_ms` 是每个文件解析后的限速休眠（默认 0）；
- 修改 `[content]`（目录/类型/配额/并发/超时等）后可以执行 `ksearchctl reload` 热重载，无需重启守护进程；根目录、exclude、data_dir 变化仍需要重启守护进程（`reload` 会明确报错）；
- 内容索引持久化在 `<data_dir>/content/index.bin`（原子写入，格式版本 2，直接保存紧凑 postings 与中文单字倒排，启动时不再从文本重建倒排）；文件大小或 mtime 不变不会重复解析；索引损坏时记录日志并自动重建；`content-reset` 可清空内容索引后重扫。

### 支持矩阵

| 类型 | 支持情况 |
|---|---|
| 纯文本 `txt/md/markdown/log/csv/json/xml` | UTF-8（含 BOM）、UTF-16 LE/BE（BOM 或无 BOM 启发式）、GB18030/GBK 自动识别 |
| `html/htm` | 去标签、解码常见实体、跳过 script/style/注释 |
| Office Open XML `docx/xlsx/pptx` | ZIP + XML 文本提取（docx 正文/页眉页脚/脚注尾注，xlsx 共享字符串与工作表并跳过公式 `<f>` 文本，pptx 幻灯片/备注页） |
| ODF `odt/ods/odp` | 提取 `content.xml` 文本 |
| `pdf` | 通过 `pdf-extract` 提取文本（支持带 ToUnicode CMap 的中文 PDF；扫描件/纯图片 PDF 无文本，不做 OCR；加密 PDF 会记录明确的“已加密”解析失败原因） |
| 旧版 Office `.doc/.xls/.ppt`、WPS `.wps/.et/.dps`、宏格式 | **不承诺、不索引**；状态和界面覆盖范围里会列出 |

限制：单文件提取文本最多 4 MiB；每个文档保存的归一化文本最多 512 KiB、倒排位置最多 100,000 个（超出标记 `truncated`，只索引前部）；解析失败/超配额/超大小的原因会记录，文件不变时下次扫描不重复解析（记录原始原因供排查）；文件变化后会重试。

### 检索语义与入口

```bash
ksearchctl content 预算 --limit 20
ksearchctl content "annual report" --limit 20
ksearchctl --json content 预算
ksearchctl search 'content:预算 ext:pdf'
ksearchctl search 'content:"annual report" type:file'
ksearchctl content-status [--json]
ksearchctl content-reindex
ksearchctl content-retry <文件路径>   # 只重试单个文件的内容解析
ksearchctl content-reset
ksearchctl reload                     # 热重载 [content] 配置
```

- 中文连续片段切成二元组（如“年度预算报告” → 年度/度预/预算/算报/报告），同时建立中文单字倒排用于单字查询；拉丁/数字连续片段切成小写词；查询按词/二元组顺序与位置连续性验证短语；
- 内容查询扩展语法（`ksearchctl content` 与 `content:` 过滤值）：`rep*`/`te?t` 通配符；`re:<正则>`/`regex:<正则>` 正则（区分大小写，支持 `(?i)`）；`"预算 报告"~2` 近邻（词按顺序，相邻词位置间隔不超过 1+2 个 token）；多条件可继续在文件名查询中用多个 `content:`（AND）或 `|`（OR）；
- **相关性排序**：内容检索结果按短语出现次数、词频和文档长度归一化评分排序（JSON 结果含 `score`，同分按路径）；`ksearchctl content` / `/v1/content` 默认按相关性返回；
- **事件驱动增量**：文件名 watcher 收到内容目录内的新增/修改/删除事件后会通知内容管理器，在约 1 秒内做一次增量重扫（合并短时间内的多次事件）；周期扫描和 `refresh` / `content-reindex` 仍保留；
- 归一化使用 NFKC + Unicode 小写；保存的归一化文本用于生成摘要 snippet（JSON 结果含 `snippet` 和 `truncated`）；
- `content:` 过滤器可和文件名/扩展名/大小/布尔表达式组合；`ksearchctl content`/`/v1/content` 直接返回内容命中路径、扩展名、大小、修改时间和摘要；
- 内容搜索 HTTP：`GET /v1/content?q=<关键词>&limit=50`、`GET /v1/content/status`；`/v1/status` 和 CLI status 里有 `content_enabled`、`content_scanning`、`content_indexed`、`content_errors`、`content_skipped`、`content_used_bytes`、`content_quota_bytes`、`content_types`、`content_unsupported_types`、`content_dir[i].path`、`content_error[i].path/reason`、`content_skip[i].path/reason` 等字段；JSON 聚合为 `content_dirs`、`content_error_details`、`content_skip_details`。

### 独立解析进程与故障隔离

- 解析在独立的 `ksearchd --content-worker` 子进程中执行（父进程通过管道发送 `EXTRACT <扩展名> <hex路径>`），子进程通过 `pre_exec` 设置 `RLIMIT_AS`（`worker_memory_mb`）和 `RLIMIT_CPU`；父进程按 `parse_timeout_secs` 设置超时；
- 超时、崩溃或异常退出时父进程会杀掉并回收 worker，把当前文件记录为解析失败并继续扫描；下一次解析自动重启 worker，守护进程不受影响（可用 `ksearchctl content-reindex` 重试变化过的文件）；
- 解析错误原因和跳过原因持久化在内容索引中，状态/JSON/界面“内容搜索覆盖范围…”可见；
- `pause` 会暂停内容扫描，`resume` 恢复；`refresh` 在完成目录对账后同时触发异步内容重扫。

## 自动化接口（阶段 3）

### 稳定 JSON 契约

所有 `ksearchctl --json ...` 在 stdout 输出单行 JSON，顶层字段固定：

- `schema_version`：当前为 `1`，只增字段不改语义，破坏性变更必须升版本；
- `ok`：`true` / `false`；
- `command`：命令名（本地参数错误时可能省略）；
- 失败时带 `error` 字符串，退出码非零；
- 搜索类响应：`query`、`limit`、`threads`、`elapsed_ms`、`count`、`results[]`；每个结果：
  `name`、`path`（UTF-8，无效字节替换为 U+FFFD）、`path_hex`（原始字节十六进制，可无损还原）、
  `kind`（`file`/`dir`）、`size`、`mtime_ns`、`source`（`base`/`delta`/`efu`）；
- `saved run` 响应 `command` 为 `saved-run`，额外带 `saved` 名称；
- `status` 的 `result` 是强类型对象：数字字段为 JSON 数字、`paused`/`rebuilding`/`http_*` 为布尔；
  `root[i].*` 聚合为 `root_details[]`，`list[i].*` 聚合为 `lists[]`；`http_bind` 未开启时为 `null`；
- `import-efu`、`export-efu`、`lists`、`roots`、`saved`、`version` 各有对应的 `command` 和字段，见命令帮助和测试。

文本模式（不加 `--json`）保持阶段 1/2 的输出格式不变。

### HTTP JSON 接口

默认关闭；只在显式设置 `--http-bind <IP:端口>`（或配置 `http_bind`）时启动。

```bash
ksearchd --config ~/.config/kylin-search/config.ini --http-bind 127.0.0.1:8765
# 或者使用程序分配端口（实际地址写入 status 的 http_bind，也可看 JSON status）
ksearchd --config ... --http-bind 127.0.0.1:0
```

接口（只支持 GET，只读）：

| 路径 | 说明 |
|---|---|
| `/v1/health`、`/v1/ping` | 服务与协议版本：`schema_version=1`、`version`、`protocol=1` |
| `/v1/search?q=<查询>&limit=50&threads=0` | 与 `ksearchctl --json search` 相同的响应结构 |
| `/v1/status` | 与 `ksearchctl --json status` 相同 |
| `/v1/lists` | 已导入 EFU 列表 |

`q` 使用 URL 百分号编码（`+` 按空格解释）；错误统一返回 JSON `{"schema_version":1,"ok":false,"error":"..."}` 和相应 4xx 状态码。

安全规则：

- 默认只建议回环地址；
- 可以用 `--http-token <令牌>`、配置 `http_token` 或环境变量 `KSEARCH_HTTP_TOKEN` 设置令牌（至少 8 个字符）；
  设置后请求必须带 `Authorization: Bearer <令牌>` 或 `?token=<令牌>`，否则返回 401；
- 绑定非回环地址必须同时显式加 `--http-allow-remote`（或 `http_allow_remote = true`）**并且**设置令牌，否则守护进程拒绝启动；启动时会打印“明文传输”警告；
- 令牌不会出现在日志、`status` 或 JSON 响应里。

### 暂停、恢复与刷新

- `ksearchctl pause`：暂停索引更新。watcher 不再读取 inotify 事件（事件留在内核队列），周期对账和自动重建也暂停；查询仍使用当前快照/覆盖层。暂停期间 `refresh`/`reindex` 会被拒绝；
- `ksearchctl resume`：恢复读取队列事件；若暂停期间队列溢出，恢复后会看到 `IN_Q_OVERFLOW` 并触发重建；
- `ksearchctl refresh`：立即执行一轮目录 mtime 对账，**等对账完成后**返回（最多 60 秒超时）；状态里 `reconcile_count` 递增；
- `ksearchctl reindex`：全量重建（异步，`status` 中 `rebuilding` 变回 `false` 且 `reindex_count` 递增即完成）。

### EFU 导入导出

```bash
ksearchctl import-efu /path/list.efu --name 项目清单
ksearchctl lists
ksearchctl search 'type:file 报告'
ksearchctl export-efu /path/export.efu
ksearchctl unimport-efu 项目清单
```

- EFU 格式：UTF-8 CSV，表头 `Filename,Size,Date Modified,Date Created,Attributes`；日期写 Windows FILETIME（100ns 自 1601-01-01 UTC 的十进制整数，0 表示未知）；导入同时兼容 `YYYY/MM/DD HH:MM:SS` 和 `YYYY-MM-DD HH:MM:SS[.小数]`（按 UTC 解释）；`Attributes` 支持十进制或 `0x` 十六进制，`0x10` 为目录、`0x20` 为存档文件；支持 BOM、带引号字段、逗号/引号转义和 CRLF/LF；
- 导入前完整解析校验，失败不会写入；成功后原始 EFU 复制到 `<data_dir>/lists/<名称十六进制>.efu`，重启自动加载；卸载会删除缓存和内存索引；
- 导入列表不扫描磁盘、不进入基础快照，是独立的内存索引；它的条目和基础快照/覆盖层一起参与查询、过滤、正则、排序和导出，结果 `source=efu`；
- 导出包含基础快照、覆盖层和所有导入列表；基础索引的条目没有创建时间，`Date Created` 用修改时间填充；目录属性 `0x10`、文件属性 `0x20`。导入条目的修改时间、创建时间和属性原样保留（往返不丢字段）。非 UTF-8 路径在 EFU 文本里无法无损表示，JSON 里的 `path_hex` 仍保留原始字节。

### 保存的搜索（收藏/筛选器共享）

- `ksearchctl saved list|add <名称> <查询...>|remove <名称>|run <名称>`；
- 默认文件 `~/.config/kylin-search/saved.tsv`（尊重 `XDG_CONFIG_HOME`；`--saved-file` 或环境变量 `KSEARCH_SAVED_FILE` 可覆盖），格式 `KSSAVED 1` 表头加十六进制名称/查询行；
- 界面菜单“保存的搜索”读取同一文件，点击即可填入并执行；“保存当前搜索…”写入同一文件；CLI 与界面（以及直接编辑/同步该文件的其他工具）共享同一份收藏/筛选器。

### 索引目录管理

- `ksearchctl roots list [--json]`：从运行中的守护进程读取当前根目录及基础快照信息；
- `ksearchctl roots add <目录> [--config <文件>]` / `roots remove <目录>`：编辑配置文件（默认 `~/.config/kylin-search/config.ini`），目录会规范化，拒绝重复和删除最后一个根目录；改写会丢失原文件注释；
- 修改配置文件后需要重启 `ksearchd` 才生效（命令输出会提示）。

### ETP 兼容性结论（阶段 3）

**阶段 3 不实现 ETP 线协议，也不声称兼容 Everything 的 ETP / `es.exe` / EverythingToolbar 等客户端。** 原因：

- ETP 没有公开的正式协议规范，版本和字段行为需要抓包和大量样本验证；当前开发环境没有可用的 Everything 客户端抓包，贸然实现“兼容”会给出不可靠的承诺；
- 阶段 3 提供的替代自动化接口已经覆盖搜索、状态、列表、导出等需求：Unix socket 行协议（稳定、本地 0600）、`ksearchctl --json` CLI 契约、仅回环/可选令牌的 `/v1` HTTP JSON、EFU 导入导出；
- 如果后续拿到 Everything 1.4/1.5 的 ETP 服务端抓包和明确的目标客户端清单，可以按抓包结果实现一个默认关闭的 ETP 子集（先做握手/版本与单关键字查询），届时再单独写明兼容的客户端、版本和限制。

## 发布加固与故障演练（阶段 5）

- **诊断命令**：`ksearchctl doctor` 输出守护进程可达性、版本、索引规模、快照 generation、重建失败、查询计数、内容索引统计和警告；`--json` 输出稳定结构。诊断结果只包含计数/状态，**不输出根目录路径、内容目录路径和文件名**；详细错误定位仍用 `content-status`（需要管理员自行查看原因）。
- **内容索引重置**：`ksearchctl content-reset` 清空内存/磁盘内容索引并立即安排重扫；不影响文件名索引。
- **预览协议**：Unix socket 新增 `PREVIEW <hex-path> [<hex-query>]`；带查询时解析其中的 `content:` 关键词，返回命中位置附近的归一化文本摘要并用 ``/`` 标记高亮区间（供界面转成高亮显示）；不带查询时返回归一化文本前部（最多 1600 字符）。内容索引未启用或文件未索引时返回错误。
- **故障演练**：`tests/phase5_fault_drill_linux.sh` 覆盖 doctor 隐私检查、`content-reset`、损坏内容索引恢复、损坏基础快照回退重建、`kill -9` 后快照复用与启动对账/内容补齐。
- **压测/浸泡**：`scripts/phase5/stress_test.py` 生成合成语料并输出构建/复用/查询/对账/内容扫描耗时、RSS 采样和浸泡结果；`scripts/phase5/README.md` 有用法。故障演练脚本也放在本目录 `tests/` 中。
- 守护进程正常退出时删除自己的 socket 文件（避免旧 socket 文件残留导致重启等待竞态）。

## 已知边界

- 停机期间原地修改文件内容不会改变父目录 mtime，目录对账发现不了；运行期间由 inotify 的 CLOSE_WRITE/ATTRIB 覆盖；
- 覆盖层不落盘，异常退出后靠“快照 + 启动对账”恢复；
- watch 添加失败只记日志，不会在之后的 REINDEX 中自动补挂；
- 内容搜索只解析配置的 `[content]` 目录和已支持类型（见支持矩阵）；旧版 Office/WPS 和 OCR 不支持；`content:` 正向过滤命中时优先使用内容倒排候选路径再补齐文件元数据，含 OR/NOT 的复杂表达式回退完整扫描；文件名复杂查询仍是一次性扫描；修改根目录/exclude/data_dir 仍需重启守护进程；
- 目录大小/修改时间未存储，界面显示为“目录”和“-”；基础快照导出的目录没有时间字段；
- 内容索引为单解析 worker（串行解析），超大文档只索引前 512 KiB/100,000 个 token；解析失败记录需文件变化或删除内容索引后才会重试；
- HTTP 只读，不提供修改类操作；没有 HTTPS/TLS，非回环绑定必须自行确认网络边界；保存的搜索不自动同步（同一用户同一机器共享文件）；
- roots 编辑不自动重启守护进程；配置文件重写不保留注释；
- 导入列表保存在内存，超大 EFU（数百万行）启动时重新解析会占用相应时间和内存。

## 协议和客户端

Unix socket 行协议（`protocol=1`，`ksearchd` 0.10.1）：

- `QUERY <mode> <limit> <threads> <hex-pattern>`：旧的文件名快速查询（文件结果，保留兼容）；
- `SEARCH <limit> <threads> <hex-query>`：新查询语法，返回 `HIT <file|dir> <size> <mtime_ns> <b|d|e> <hex-path>`（`b` 基础、`d` 增量、`e` 导入列表）；
- `STATUS`：key=value 行，阶段 3 新增 `paused`、`reconcile_count`、`protocol`、`daemon_version`、`http_*`、`list_count`、`list[i].*`；
- `PAUSE`、`RESUME`、`REFRESH`、`REINDEX`、`VERSION`、`PING`、`SHUTDOWN`；
- `CONTENT <limit> <hex-query>`（`OK <n>` + `CHIT <size> <mtime_ns> <ext> <truncated 0|1> <score> <hex-path> <hex-snippet>` + `END`）、`CONTENT_STATUS`、`CONTENT_REINDEX`、`CONTENT_RETRY <hex-path>`、`CONTENT_RESET`、`PREVIEW <hex-path> [<hex-query>]`、`RELOAD`（热重载 [content] 配置）；
- `LISTS`、`IMPORT <hex-name> <hex-path>`、`UNIMPORT <hex-name>`、`EXPORT`（`OK <n>` + `ENTRY <file|dir> <size> <mtime_ns> <created_ns> <attrs> <hex-path>` + `END`）。

socket 权限 0600；路径和查询文本用十六进制编码。

## 构建与测试

需要 Rust 1.88 及以上（依赖 `encoding_rs`、`zip`、`pdf-extract` 等，见 `Cargo.toml` / `Cargo.lock`）；`Cargo.lock` 为 v4 格式，请使用较新的稳定版 Cargo。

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
bash tests/phase3_api_linux.sh            # JSON 契约、HTTP、暂停/刷新、EFU、保存搜索、roots
bash tests/phase4_content_linux.sh        # 内容扫描/解析、短语检索、content:、worker 隔离、配额
bash tests/phase5_fault_drill_linux.sh    # doctor、content-reset、损坏索引/快照、kill -9 恢复
bash tests/phase6_second_tier_linux.sh    # 并行 worker、单字/通配符/正则/近邻、content-retry、热重载
```

阶段 5 压测/浸泡脚本在仓库 `scripts/phase5/stress_test.py`，用法见 `scripts/phase5/README.md`。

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
- `src/engine.rs`：基础快照 + 覆盖层 + 导入列表、`search`、目录对账、后台重建、EFU 导出视图、内容过滤求值。
- `src/inotify.rs`：inotify 监听、目录对账驱动、暂停/刷新处理。
- `src/content.rs`：内容配置、归一化、中文二元组/拉丁词位置倒排、短语搜索、持久化、独立 worker 管理与故障隔离。
- `src/content_extract.rs`：TXT/HTML/OOXML/ODF/PDF 文本提取与编码识别。
- `src/protocol.rs`：十六进制与单行消息。
- `src/efu.rs`：Everything EFU 解析/写出与 FILETIME 转换。
- `src/api.rs`：JSON 契约版本、转义、搜索/状态/列表 JSON 构造。
- `src/http.rs`：HTTP 请求解析、URL 解码与响应构造。
- `src/saved.rs`：保存的搜索文件读写。
- `src/bin/ksearchd.rs`、`src/bin/ksearchctl.rs`：守护进程与客户端。
- `tests/*.sh`：六套守护进程端到端回归测试；界面测试在 `phase2/gui/tests/`。
