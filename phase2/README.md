# 麒麟文件搜索：阶段 4 完整包（内容搜索/自动化接口/桌面增强）

本包包含三个可执行文件：

| 文件 | 作用 |
|---|---|
| `ksearchd` | 守护进程：快照、增量覆盖层、inotify、目录对账、查询引擎、内容解析 worker、HTTP JSON 接口 |
| `ksearchctl` | 命令行客户端：搜索/JSON、内容检索、状态与索引控制、EFU 导入导出、保存搜索、roots 配置管理 |
| `ksearchgui` | Qt5 图形界面（含内容覆盖范围菜单、保存的搜索、导入列表来源显示） |

详细说明在 `docs/ksearchd.md` 和 `docs/ksearchgui.md`。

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
# 守护进程六套回归测试（临时目录，不访问真实数据）
bash tests/smoke_linux.sh
bash tests/snapshot_reconcile_linux.sh
bash tests/query_search_linux.sh
bash tests/multiroot_config_linux.sh
bash tests/phase3_api_linux.sh   # JSON 契约、HTTP、暂停/刷新、EFU、保存搜索、roots
bash tests/phase4_content_linux.sh  # 内容解析、短语检索、content:、worker 隔离、配额

# 界面测试（需要 DISPLAY，或 xvfb-run，或 QT offscreen 插件）
bash tests/smoke_gui_linux.sh
bash tests/autostart_launch_linux.sh   # 自启、单实例锁、界面自动拉起、后台查询
```

## 已知边界

- 复杂表达式（布尔/通配符/过滤器）会扫描全部条目，简单单词走索引快速路径；结果同时有文件和目录时交替合并显示，可用 `type:file` / `type:dir` 限定；
- 没有预览面板、筛选侧栏和历史记录；已有基于共享文件的“保存的搜索”；排序时最多对每类 50,000 个候选排序；
- HTTP 接口只读且无 TLS；ETP 未实现，替代接口为 CLI JSON / 回环 HTTP JSON / EFU；
- 内容搜索只覆盖配置的 `[content] dir`，不做 OCR、旧版二进制 Office（doc/xls/ppt）和 WPS 私有格式；超大文档只索引前 512 KiB/100,000 个 token；解析失败记录需文件变化或重建内容索引后才会重试；
- 目录结果不带大小/修改时间；
- 界面只有一个后台查询线程，在途复杂查询不能强制取消；
- 停机期间原地修改文件内容、不改文件名的情况，目录对账发现不了（运行期间由 inotify 覆盖）；
- 全局快捷键仅 X11；Wayland 下自动禁用；
- 详见 `docs/ksearchd.md`、`docs/ksearchgui.md`。

## 包内结构

```
kylin-search-p4/
├── ksearchd / ksearchctl / ksearchgui
├── README.md
├── docs/{ksearchd.md, ksearchgui.md}
├── tests/{smoke_linux.sh, snapshot_reconcile_linux.sh, query_search_linux.sh, multiroot_config_linux.sh, phase3_api_linux.sh, phase4_content_linux.sh, smoke_gui_linux.sh, autostart_launch_linux.sh}
└── source/
    ├── phase1/ksearch/    # 守护进程源码、Cargo 工程、测试
    └── phase2/gui/        # Qt5 界面源码、CMake、Dockerfile、测试
```
