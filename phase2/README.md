# 麒麟文件搜索：阶段 5 完整包（发布加固/桌面体验/内容增强）

本包包含三个可执行文件：

| 文件 | 作用 |
|---|---|
| `ksearchd` | 守护进程：快照、增量覆盖层、inotify、目录对账、查询引擎、内容解析 worker、HTTP JSON 接口 |
| `ksearchctl` | 命令行客户端：搜索/JSON、内容检索、doctor 诊断、状态与索引控制、EFU 导入导出、保存搜索、roots 配置管理 |
| `ksearchgui` | Qt5 图形界面（筛选侧栏、历史、预览、文件操作、内容覆盖范围、保存的搜索） |

详细说明在 `docs/ksearchd.md` 和 `docs/ksearchgui.md`；界面内置使用手册（菜单“帮助 → 使用手册”、托盘“使用手册”或 `F1`），手册原文见 `docs/user-manual.html`（源文件 `phase2/gui/docs/user-manual.html`，通过 Qt 资源内嵌进 `ksearchgui`，离线可用）。

## 用户级安装方式改进（0.12.0）

- **统一安装脚本 `install.sh`**：包根和 `scripts/install.sh` 提供标准用户级安装生命周期，`setup.sh` 保留为兼容别名（转发到 `install.sh`）：
  - 新安装默认目录改为 `~/.local/opt/kylin-search`；升级自动检测应用菜单入口、`~/.local/bin/kylin-search` 链接和遗留目录 `~/apps/kylin-search`，旧安装保持原目录原地升级；
  - 安装/升级默认创建或刷新用户应用菜单入口/图标，并在 `~/.local/bin` 创建 `kylin-search`、`ksearchctl`、`ksearchd` 三个命令符号链接；`~/.local/bin` 不在 PATH 时给出提示；`--no-menu` 可跳过菜单入口；
  - 新增 `--status`（只读状态）、`--uninstall`（移除程序/备份/菜单/链接/用户级自启，保留配置与数据）、`--purge`（额外清理默认配置与数据目录）；保留 `--target`、`--setup`、`--no-launch`、`--rollback`；
  - `--uninstall`/`--status` 不依赖源包，可在安装目录内直接运行；所有写操作仍限于当前用户目录，不需要 root。
- **双击图形安装入口**：包根新增可执行 `安装麒麟文件搜索.desktop`（`Terminal=true`），通过 `%k` 定位同目录 `./install.sh`；双击后在终端显示安装进度并弹出首次配置向导。桌面环境若提示启动器不受信任，需允许运行/信任，或改用终端命令 `./install.sh`。
- **测试与文档**：`setup_install_linux.sh` 扩展覆盖默认安装、`--no-menu`、状态、遗留/桌面入口升级、回滚、安装目录内卸载、purge 和启动器路径解析；使用手册、README 同步更新。

## 使用手册 / 帮助功能（0.11.0）

- **内置使用手册**：`phase2/gui/docs/user-manual.html` 通过 `resources.qrc` 编译进 `ksearchgui`，不依赖外部文件或浏览器；覆盖快速开始、安装/升级/回滚/卸载、界面说明、查询语法、内容搜索、配置与数据位置、CLI/HTTP 接口、FAQ、隐私边界和快捷键；
- **打开方式**：主窗口菜单“帮助 → 使用手册”、托盘右键菜单“使用手册”，或快捷键 `F1`；以非模态对话框打开，可同时对照手册操作主窗口，目录支持内部锚点跳转；
- **配套文档**：发布包 `docs/user-manual.html` 与源码 `phase2/gui/docs/user-manual.html` 同步，便于在未启动界面时直接用浏览器查看。

## 第二梯队内容搜索增强（0.10.0）

- **并行解析与限速**：`[content]` 新增 `workers`（默认 2）、`worker_nice`（默认 10，Linux `setpriority` 降低 CPU 优先级）、`throttle_ms`（文件间限速）；扫描任务按 worker 池并行解析，空闲时保留 worker 进程，崩溃自动重启并重试当前文件一次。
- **内容索引启动优化**：内容索引格式升到 v2，直接持久化紧凑 postings 和中文单字倒排，启动时不再从归一化文本重建倒排；v1 旧内容索引会记录日志并自动重建。
- **查询语义扩展**：中文单字走单字倒排；`content` 支持通配符 `*`/`?`、正则 `re:<正则>`/`regex:<正则>`、近邻 `"词1 词2"~N`；主搜索 `content:` 正向过滤优先用内容倒排候选路径再补齐文件元数据（含 OR/NOT 时回退完整扫描）。
- **热重载**：`ksearchctl reload` / 协议 `RELOAD` 重读配置文件，仅内容配置变化（目录/类型/配额/并发/超时/限速等）时原地替换内容服务并重扫；根目录/exclude/data_dir 变化明确报错并需要重启。GUI 配置向导保存后优先尝试热重载，失败再询问重启。
- **解析与重试**：XLSX 跳过公式 `<f>` 文本；PDF 加密/非法文件给出更明确失败原因；`ksearchctl content-retry <文件>` 可只重试单个文件，无需全量重扫。

## 第一梯队体验增强（0.8.0）

- **内容命中摘要与高亮**：预览面板向守护进程发送当前查询（`PREVIEW <path> <query>`），返回 `content:` 关键词附近的摘要并以黄色高亮命中项；未命中/未索引时回退到文件属性与提示。
- **保存的搜索管理**：界面新增“管理保存的搜索…”对话框，可执行、编辑查询、重命名、删除已保存搜索。
- **维护菜单**：新增“诊断状态…”（与 CLI doctor 等价的计数/警告摘要，不显示路径和文件名）、“重置内容索引…”、“打开配置目录”、“打开数据目录”。
- **多选与批量操作**：结果表支持 Ctrl/Shift 多选；右键批量复制路径/文件名、批量属性摘要、批量移到回收站（确认）、批量永久删除（二次确认）；拖出多个文件时携带全部选中 URI。
- 守护进程 `PREVIEW` 协议支持可选查询参数并输出高亮标记；新增内容预览单元测试。

## 阶段 5 新增

- **压测与故障演练**：新增 `scripts/phase5/stress_test.py` 压测/浸泡脚本（语料生成、构建/复用/查询/对账/内容事件耗时、RSS 采样、增量校验），以及 `tests/phase5_fault_drill_linux.sh`（doctor 隐私检查、content-reset、损坏内容索引/快照恢复、kill -9 后快照复用和启动对账）。
- **诊断与运维**：`ksearchctl doctor [--json]` 输出索引/内容/快照统计和警告，不输出根目录路径与文件名；`ksearchctl content-reset` 清空内容索引后重扫；正常退出时清理 socket。
- **内容搜索增强**：内容命中按短语出现次数/词频/长度归一化相关性评分排序（JSON 输出 `score`）；内容目录内的文件变化通过 inotify/对账事件触发约 1 秒内的增量内容重扫，不再只能等 60 秒周期或手动触发。
- **引导安装与首次配置**：
  - 程序包根目录新增安装脚本（0.12.0 起统一为 `install.sh`，`setup.sh` 为兼容别名）：首次安装把程序复制到用户目录并打开 `ksearchgui --setup` 引导向导；已安装时再次运行会自动检测原安装目录、停止旧守护进程/界面、备份旧版本到 `<目录>.bak` 并原地升级，保留配置/索引/保存的搜索；支持 `--rollback` 回滚、`--setup` 强制重新配置；
  - 首次运行且没有配置文件时界面也会自动弹出多页引导向导（欢迎 → 索引根目录 → 内容搜索 → 配额/选项/完成），可勾选安装应用菜单入口和开机自启，完成后自动启动守护进程和主界面；
  - 界面菜单/托盘保留“配置向导…”：可随时编辑索引根目录、启用内容搜索、内容目录、索引类型、单文件大小上限、内容索引配额、解析超时、周期重扫间隔、解析进程内存上限；保存后提示并可在界面自动拉起模式下重启守护进程；
  - `scripts/install_app_entry.sh` + `icons/kylin-search.svg`：安装/卸载当前用户的应用菜单入口和图标（`~/.local/share/applications/kylin-search.desktop`、`~/.local/share/icons/hicolor/scalable/apps/kylin-search.svg`），不写系统目录、不需要 root；
- **桌面体验补齐**：
  - 左侧“筛选”侧栏：类型（文件/目录）、扩展名、大小预设、修改时间预设，自动拼接到查询条件；可一键清除；
  - 左侧“最近搜索”历史：持久化到 `~/.config/kylin-search/history.tsv`（最多 50 条，单击重跑，可清空）；
  - 右侧预览面板：显示选中结果的属性及内容索引中的归一化文本摘要（通过新增 `PREVIEW` 协议读取，最多 1600 字符）；
  - 文件操作：右键新增“属性”“移到回收站”（按 XDG Trash 规范写 `files/` + `info/*.trashinfo`，支持跨文件系统复制回退）“永久删除”（二次确认）；
  - 结果行支持拖出文件（`text/uri-list`），可拖到文件管理器或桌面。

## 阶段 4 新增

- **选择性内容搜索**：配置 `[content]` 的 `enabled = true` 和 `dir = ...` 后启用；默认关闭时不建内容索引、不启动解析 worker、零额外占用。
- **独立解析 worker**：`ksearchd --content-worker` 独立进程解析，带内存/CPU 限制和超时；崩溃、超时只终止 worker，不影响守护进程；失败原因记录且文件不变不重试。
- **首期格式**：TXT/UTF-8/UTF-16/GB18030、HTML、DOCX/XLSX/PPTX、ODT/ODS/ODP、PDF（含中文 ToUnicode）；旧版 Office/WPS 明确不索引，不在支持矩阵内的不承诺。
- **位置倒排索引**：中文二元组 + 拉丁词，短语用位置连续性验证；归一化文本按配额保存用于摘要；内容索引持久化在 `<data_dir>/content/index.bin`。
- **查询与接口**：主搜索支持 `content:关键词` / `content:"短语"` 过滤器；新增 `ksearchctl content`、`content-status`、`content-reindex`；HTTP 新增 `/v1/content`、`/v1/content/status`；状态/JSON 输出覆盖目录、已索引/失败/跳过数量、配额、未支持类型和错误明细。
- **界面覆盖提示**：菜单/托盘新增“内容搜索覆盖范围…”，显示覆盖目录、已索引/未索引类型、文档统计、配额、解析失败原因；搜索提示支持 `content:`。

## 阶段 3 新增

- **CLI 稳定 JSON 契约**：`ksearchctl --json ...`（`schema_version=1`），覆盖 `search`/`query`/`status`/`pause`/`resume`/`refresh`/`reindex`/`lists`/`import-efu`/`export-efu`/`saved`/`roots`/`version`；文本输出保持旧格式不变。
- **HTTP JSON 接口**：默认关闭；`--http-bind 127.0.0.1:8765` 开启回环服务（`/v1/health`、`/v1/status`、`/v1/search`、`/v1/lists`）；可用 `--http-token`/`http_token`/`KSEARCH_HTTP_TOKEN` 设置 Bearer 令牌；非回环绑定必须显式 `--http-allow-remote` 且带令牌，并打印明文传输警告。
- **暂停/恢复/刷新**：`ksearchctl pause|resume|refresh`；`refresh` 同步完成目录 mtime 对账后返回。
- **EFU 导入导出**：`import-efu`、`lists`、`unimport-efu`、`export-efu`；导入列表持久化在数据目录 `lists/`，重启自动加载，作为不扫描磁盘的独立内存索引参与查询/过滤/排序，结果来源显示“导入”，字段往返不丢。
- **保存的搜索（收藏/筛选器共享）**：`ksearchctl saved ...` 与界面菜单“保存的搜索”共享 `~/.config/kylin-search/saved.tsv`。
- **索引目录管理**：`ksearchctl roots list/add/remove`；`add/remove` 编辑配置文件，重启 `ksearchd` 后生效。
- **ETP 结论**：阶段 3 不实现也不声称兼容 ETP 线协议（无正式规范、缺少抓包样本），替代接口为 Unix socket 协议、CLI JSON 和回环 HTTP JSON；EFU 可与 Everything 文件列表互导。

## 原有功能（P1/P2）

- **Qt5 界面**：搜索框直接输入查询表达式，结果表格显示名称/路径/大小/修改时间/来源；双击打开，右键打开、定位、复制路径/文件名；托盘、`Ctrl+Alt+F` 全局快捷键、用户级开机自启。
- **查询语法**：空格 AND、`|` OR、`!` NOT、括号、引号短语、通配符 `*` `?`，以及 `ext:`、`type:`、`size:`、`dm:`、`path:`、`regex:` 过滤和 `sort:`/`order:` 排序。
- **目录结果**：基础快照里的目录和运行期间新建的目录都能被搜到；`type:dir` 可只搜目录。
- **Unicode 规范化**：有效 UTF-8 文件名按 NFKC + Unicode 小写折叠匹配（全角/半角、NFC/NFD 等价；不处理 ß→ss 特例）。
- 界面和守护进程都同时包含阶段 1b 的快照复用、启动/周期目录对账。

## P1 增强

- **配置文件与多根目录**：INI 风格配置（`config.example.ini`），多个 `[root]`、相对/绝对 `exclude`、data_dir/socket/阈值；`--config` 或默认 `~/.config/kylin-search/config.ini`；配置变化会自动使旧快照失效并重建。
- **守护进程自启 + 单实例锁**：`./ksearchd [参数] --install-autostart` 写用户级 `~/.config/autostart/ksearchd.desktop`，`--uninstall-autostart` 删除；同一数据目录用 `ksearchd.lock` 防止重复实例。
- **界面自动拉起守护进程**：`ksearchgui` 连不上 socket 时自动启动 `ksearchd`（同目录/PATH；可用 `--daemon`、`--config`、`--no-launch-daemon` 控制），就绪后自动发出待执行查询。
- **界面后台查询**：查询在独立 QThread 执行；只保留最新请求，过期结果丢弃，界面不阻塞。
- **界面分页与排序**：初始 100 条，“加载更多”每次翻倍至最多 5,000 条；点击列头可按当前结果排序；路径列中间省略并保留完整路径 tooltip。
- **查询增强**：`regex:"..."` 正则、`sort:name|path|size|dm|type` 和 `order:asc|desc`、NFKC 规范化。

**升级注意**：索引格式版本升到了 4，旧版本快照会被视为不兼容，新 `ksearchd` 首次启动会自动全量重建一次，不需要手工删文件。

## 在麒麟上快速开始

所有文件解压到同一个目录，不需要 root、不需要安装。

```bash
# 1. 启动守护进程（前台或后台）
./ksearchd --root ~/bench/everything-corpus-500k \
    --data-dir ~/bench/ksearch-daemon-data \
    --socket /tmp/ksearchd-500k.sock &

# 2. 命令行验证新查询语法
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'type:file 报告 !草稿' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'type:dir 报告' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'ext:pdf sort:size order:desc' --limit 10
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'regex:"^报告.*\.pdf$" type:file' --limit 10

# 3. 启动界面（守护进程未运行时可自动拉起）
./ksearchgui --socket /tmp/ksearchd-500k.sock

# 4. 结束守护进程
./ksearchctl --socket /tmp/ksearchd-500k.sock shutdown
```

- 搜索框示例：`报告 ext:pdf`、`项目 | 方案`、`!草稿`、`type:dir 报告`、`size:>10m`、`path:项目`、`"alpha beta"`、`rep*.txt`、`regex:"^报告.*\.pdf$"`、`sort:size order:desc`；
- 全局快捷键默认 `Ctrl+Alt+F`；关闭窗口驻留托盘；“菜单 → 开机自动启动”只写 `~/.config/autostart/ksearchgui.desktop`；
- `ksearchgui` 启动时如果守护进程未运行，会自动拉起同目录/PATH 里的 `ksearchd`（`--no-launch-daemon` 可关闭；`--config` 可指定守护进程配置）；
- 守护进程可单独注册开机自启：`./ksearchd --config <配置> --install-autostart`，`--uninstall-autostart` 删除；同一数据目录有单实例锁，重复启动会立即退出；
- `ksearchgui` 依赖系统已有的 Qt5 5.12.x 运行库（`libQt5Core/Gui/Widgets`）和 libX11，目标麒麟已带 Qt 5.12.12。界面在 `ubuntu:20.04`（Qt 5.12.8、glibc 2.31）中构建，源码和 Docker 构建脚本在 `source/phase2/gui/`；
- 界面尚未在目标机验证 UKUI 主题、fcitx 输入和全局快捷键的最终表现，需要在麒麟桌面上实测。

## 自动测试

先把三个二进制放在同一个目录，再运行：

```bash
# 守护进程七套回归测试（临时目录，不访问真实数据）
bash tests/smoke_linux.sh
bash tests/snapshot_reconcile_linux.sh
bash tests/query_search_linux.sh
bash tests/multiroot_config_linux.sh
bash tests/phase3_api_linux.sh   # JSON 契约、HTTP、暂停/刷新、EFU、保存搜索、roots
bash tests/phase4_content_linux.sh  # 内容解析、短语检索、content:、worker 隔离、配额、事件增量
bash tests/phase5_fault_drill_linux.sh  # doctor、content-reset、损坏索引/快照、kill -9 恢复
bash tests/phase6_second_tier_linux.sh  # 并行 worker、单字/通配符/正则/近邻、content-retry、热重载

# 界面测试（需要 DISPLAY，或 xvfb-run，或 QT offscreen 插件）
bash tests/smoke_gui_linux.sh
bash tests/autostart_launch_linux.sh   # 自启、单实例锁、界面自动拉起、后台查询
bash tests/install_app_entry_linux.sh  # 应用菜单入口/图标安装与卸载
bash tests/setup_install_linux.sh      # install.sh 安装/状态/升级/回滚/卸载/图形入口
```

## 已知边界

- 复杂表达式（布尔/通配符/过滤器）会扫描全部条目，简单单词走索引快速路径；结果同时有文件和目录时交替合并显示，可用 `type:file` / `type:dir` 限定；
- 界面提供预览面板、筛选侧栏、最近搜索历史与基于共享文件的“保存的搜索”；列头排序只对当前已加载结果排序，全局排序用查询语法 `sort:`/`order:`，排序时最多对每类 50,000 个候选排序；
- HTTP 接口只读且无 TLS；ETP 未实现，替代接口为 CLI JSON / 回环 HTTP JSON / EFU；
- 内容搜索只覆盖配置的 `[content] dir`，不做 OCR、旧版二进制 Office（doc/xls/ppt）和 WPS 私有格式；超大文档只索引前 512 KiB/100,000 个 token；解析失败的文件可在修复后用 `ksearchctl content-retry <路径>` 单独重试，或变化/重建内容索引后自动重试；
- 目录结果不带大小/修改时间；
- 界面只有一个后台查询线程，在途复杂查询不能强制取消；
- 停机期间原地修改文件内容、不改文件名的情况，目录对账发现不了（运行期间由 inotify 覆盖）；
- 全局快捷键仅 X11；Wayland 下自动禁用；
- 详见 `docs/ksearchd.md`、`docs/ksearchgui.md`。

## 包内结构

```
kylin-search-p5/
├── ksearchd / ksearchctl / ksearchgui
├── install.sh / setup.sh          # 用户级安装/升级/回滚/卸载；setup.sh 为兼容别名
├── 安装麒麟文件搜索.desktop       # 双击图形安装入口（调用同目录 install.sh）
├── README.md
├── docs/{ksearchd.md, ksearchgui.md, user-manual.html}
├── tests/{smoke_linux.sh, snapshot_reconcile_linux.sh, query_search_linux.sh, multiroot_config_linux.sh, phase3_api_linux.sh, phase4_content_linux.sh, phase5_fault_drill_linux.sh, phase6_second_tier_linux.sh, smoke_gui_linux.sh, autostart_launch_linux.sh, install_app_entry_linux.sh, setup_install_linux.sh}
├── scripts/{install.sh, setup.sh, installer.desktop, install_app_entry.sh}
├── scripts/phase5/{stress_test.py, README.md}   # 压测/浸泡脚本
└── source/
    ├── phase1/ksearch/    # 守护进程源码、Cargo 工程、测试
    ├── phase2/gui/        # Qt5 界面源码、CMake、Dockerfile、测试
    └── scripts/           # 安装脚本与压测脚本源码
```
