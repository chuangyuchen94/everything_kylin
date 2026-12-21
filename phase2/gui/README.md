# ksearchgui：Qt5 界面

`ksearchgui` 是 `ksearchd` 的桌面界面，用 Qt5 Widgets 写成，面向麒麟 UKUI 的 X11 会话。

## 功能

- 搜索框：直接输入文件名或查询语法（空格 AND、`|` OR、`!` NOT、引号、通配符，以及 `ext:`、`type:`、`size:`、`dm:`、`path:`、`regex:`、`content:` 过滤），输入后 60 ms 去抖查询；
- 结果表格：名称、完整路径（中间省略，悬停看完整路径）、大小、修改时间、来源（基础/增量/导入）；目录行以 `/` 结尾，大小显示“目录”；点击列头可按该列排序（再点切换升/降序）；支持把结果行拖出为 `text/uri-list`；
- 双击打开文件；右键菜单：打开、打开所在文件夹、复制路径、复制文件名、属性、移到回收站、永久删除（二次确认）；移到回收站按 XDG Trash 规范写入 `files/` 与 `info/*.trashinfo`；
- **多选与批量操作**：支持 Ctrl/Shift 多选结果；批量复制路径/文件名（每行一个）、批量查看属性摘要、批量移到回收站（确认）、批量永久删除（二次确认）；拖出时一次携带所有选中文件；
- **筛选侧栏**：左侧可设置类型（文件/目录）、扩展名、大小预设、修改时间预设，条件自动拼接到查询；可一键清除筛选；
- **最近搜索历史**：左侧显示最近 50 条查询（保存在 `~/.config/kylin-search/history.tsv`，可用环境变量 `KSEARCH_HISTORY_FILE` 覆盖），单击重跑，可清空；
- **预览面板**：右侧显示选中结果的名称/路径/大小/修改时间/来源；通过 `PREVIEW <path> <query>` 协议显示内容索引中命中位置附近的归一化文本摘要，并用黄色高亮当前查询的 `content:` 关键词（最多约 1600 字符）；未建立内容索引时给出提示；多选时显示已选数量；
- 打开所在文件夹优先调用 `gdbus` 的 `org.freedesktop.FileManager1.ShowItems`，失败时退回 `xdg-open` 打开父目录；
- 全局快捷键 `Ctrl+Alt+F` 显示并聚焦搜索框（X11 抓键）；
- 系统托盘：点击显示主窗口，菜单提供“显示主窗口”“配置向导…”“内容搜索覆盖范围…”“开机自动启动”“使用手册”“退出”；
- **帮助（使用手册）**：菜单“帮助 → 使用手册”、托盘菜单“使用手册”或快捷键 `F1` 打开非模态帮助窗口；手册 HTML（`docs/user-manual.html`）通过 `resources.qrc` 内嵌到程序内，离线可用、不需要外部浏览器，目录支持内部锚点跳转，内容覆盖快速开始、安装/升级/回滚/卸载、界面说明、查询语法、内容搜索、配置与数据位置、CLI/HTTP 接口、常见问题和快捷键；
- **内容搜索覆盖范围**：菜单/托盘“内容搜索覆盖范围…”读取守护进程状态，显示内容索引是否启用、覆盖目录、已索引类型、未索引类型（旧版 Office/WPS 等）、已索引/解析失败/跳过数量、配额占用、最近扫描错误和失败文件原因；未启用时给出 `[content]` 配置示例；
- **保存的搜索（与 CLI 共享）**：菜单“保存的搜索”读取 `$XDG_CONFIG_HOME/kylin-search/saved.tsv`（默认 `~/.config/kylin-search/saved.tsv`，可用环境变量 `KSEARCH_SAVED_FILE` 覆盖）；点击已保存项填入并执行；“保存当前搜索…”把当前查询写入同一文件；新增“管理保存的搜索…”对话框，可执行、编辑查询、重命名、删除；
- **维护菜单**：菜单“维护”子菜单提供“诊断状态…”（索引/快照/内容统计和警告，不显示路径/文件名）、“重置内容索引…”（确认后清空内容索引并重扫）、“打开配置目录”、“打开数据目录”；
- **配置向导**：菜单/托盘“配置向导…”可图形化编辑：
  - 索引根目录（添加/移除目录）；
  - 内容搜索开关、内容目录、索引类型（勾选支持的 TXT/HTML/OOXML/ODF/PDF 类型）；
  - 单文件大小上限、内容索引配额、解析超时、周期重扫间隔、解析进程内存上限、解析并发数、解析进程 nice、文件间限速间隔；
  - 仅内容配置变化时优先调用 `RELOAD` 热重载生效（无需重启）；根目录/exclude/data_dir 变化仍提示重启守护进程；
  - 保存到启动参数指定的 `--config` 或默认 `~/.config/kylin-search/config.ini`，保留原有 `[general]` 内容；校验目录存在性并提示内容目录是否位于索引根目录内；保存后可询问是否立即重启守护进程（界面自动拉起模式下）；
- “开机自动启动”只写用户级 `~/.config/autostart/ksearchgui.desktop`，不写系统目录、不需要 root；
- 窗口关闭时驻留托盘（托盘不可用时直接退出）；`--hidden` 可在启动时只驻留托盘；
- **自动拉起守护进程**：启动时如果 socket 连不上，会自动在图形程序同目录或 PATH 里找 `ksearchd` 并后台启动它，轮询到就绪后再发查询；首次构建索引可能需要几秒。可以通过 `--daemon <路径>`、`--config <文件>`、`--no-launch-daemon` 控制；
- **后台查询线程**：查询在独立 QThread 中执行，界面不阻塞；输入变化时只保留最新请求，过期结果会被丢弃（同一时间只有一个在途查询）；
- **分页/加载更多**：初始显示 100 条，命中达到上限时“加载更多”按钮可用，每次把上限翻倍，最多 5,000 条；
- **安装/首次配置引导向导**：首次运行且没有配置文件时自动弹出（也可用 `--setup` 强制打开）：
  1. 欢迎页说明绿色免安装和步骤；
  2. 选择索引根目录（默认建议已有的 `~/文档`、`~/桌面`、`~/下载`，可添加/移除）；
  3. 可选启用内容搜索，选择内容目录和索引类型；
  4. 设置配额/解析参数，并勾选“登录时自动启动”和“创建应用菜单入口和图标”；
  完成后保存配置、执行附加选项，并自动启动守护进程和主界面。
- `--self-test` / `--self-test-async` / `--self-test-launch` 无头模式：不进入事件循环，执行一次查询检查结果模型（分别测试同步查询、后台查询线程、自动拉起守护进程+后台查询），可选 `--screenshot` 保存界面截图；`--self-test-help` 检查内嵌使用手册能加载、目录锚点能跳转，并可用 `--screenshot` 保存帮助窗口截图。

## 已知限制

- 查询只有一个后台线程，在途时不能强制取消；极端复杂的查询会让最新结果等待前一个查询结束（但界面不卡）；
- 收藏以“保存的搜索”（共享文件）实现；预览面板只显示属性与内容索引里的归一化文本前部，不做图片/富文本渲染；列排序只对当前已加载的结果排序，不会重新向守护进程请求全局排序（全局排序可用查询语法 `sort:size order:desc`）；
- 全局快捷键只支持 X11（目标机当前为 X11）；Wayland 下自动禁用并提示；
- 如果配置文件里自定义了 `socket`，启动界面时也要用相同的 `--socket` 连接（界面自动拉起守护进程时会把 `--socket` 传给守护进程，覆盖配置里的 socket）；
- 没有单实例保护，可以启动多个窗口，但守护进程本身是单实例；
- 运行依赖系统 Qt5 5.12.x 运行库（`libQt5Core/Gui/Widgets`）和 libX11；目标麒麟已带 Qt 5.12.12；
- 主题跟随 Qt/UKUI，没有自带图标主题回退到绘制图标；fcitx 输入法行为需要在目标机实测。

## 应用菜单入口与图标安装

包内 `scripts/install_app_entry.sh` 和 `icons/kylin-search.svg` 用于安装当前用户的应用菜单入口（不写系统目录、不需要 root）：

```bash
# 在包含 ksearchgui 的运行目录（或包根目录）执行
bash scripts/install_app_entry.sh
# 自定义程序目录
bash scripts/install_app_entry.sh --app-dir /path/to/kylin-search
# 卸载
bash scripts/install_app_entry.sh --uninstall
```

安装位置：

- `$XDG_DATA_HOME/applications/kylin-search.desktop`（默认 `~/.local/share/applications/`）；
- `$XDG_DATA_HOME/icons/hicolor/scalable/apps/kylin-search.svg`。

desktop 入口使用绝对路径指向 `ksearchgui` 和安装后的图标；程序目录含空格时 Exec 会正确加引号。安装后如果菜单没有立即显示，可稍候或重新登录桌面会话。

## 构建（本地 Docker）

界面在 `ubuntu:20.04` + Qt 5.12.8 开发包中构建（glibc 2.31，与麒麟一致），链接时依赖系统 Qt5 运行库。镜像里有 Xvfb、X11 头文件和无头测试所需字体。

```bash
# 在仓库根目录执行
bash phase2/gui/build_in_docker.sh
```

脚本会构建 `ksearch-qt-builder:20.04` 镜像（首次需要 apt 下载），然后在容器里运行 CMake，产物在 `phase2/gui/build/ksearchgui`。

手工等价命令：

```bash
docker build -t ksearch-qt-builder:20.04 -f phase2/gui/docker/Dockerfile phase2/gui/docker
docker run --rm -v "$PWD:/work" -w /work/phase2/gui ksearch-qt-builder:20.04 \
    bash -lc 'cmake -S . -B build -DCMAKE_BUILD_TYPE=Release && cmake --build build -j$(nproc)'
```

## 无头测试（Docker）

在 `ksearch-qt-builder:20.04` 镜像里，把 `ksearchd`、`ksearchctl`、`ksearchgui` 和 `tests/smoke_gui_linux.sh` 放到同一个目录，运行：

```bash
bash tests/smoke_gui_linux.sh
```

脚本会启动守护进程、用 Xvfb 运行界面自测，检查带过滤语法的查询和目录结果，并验证截图生成。

## 引导安装与升级（推荐普通用户）

### 安装 / 升级（用户级，无需 root）

在解压后的程序包根目录执行：

```bash
./install.sh
```

也可以双击包根目录的 `安装麒麟文件搜索.desktop`：`Terminal=true` 的图形安装入口会在终端执行同一脚本，复制完成后弹出 `ksearchgui --setup` 首次配置向导。若 UKUI/Peony 提示启动器不受信任，请选择允许运行/信任，或改用终端命令。旧命令 `bash setup.sh` 保留为 `install.sh` 的兼容别名。

脚本会：

1. **首次安装**：把程序复制到 `~/.local/opt/kylin-search`（可用 `--target <目录>` 指定；只写用户目录，不需要 root）；
2. 自动创建应用菜单入口“麒麟文件搜索”/图标（`scripts/install_app_entry.sh`），并在 `~/.local/bin` 创建 `kylin-search`、`ksearchctl`、`ksearchd` 三个符号链接；`--no-menu` 可跳过菜单入口；
3. 启动 `ksearchgui --setup` 打开首次配置引导向导，选择索引目录、可选内容搜索、配额和开机自启；配置向导完成后自动拉起守护进程和主界面。

**常用选项**：

```bash
./install.sh --status          # 只读查看安装路径、版本、菜单/命令链接/自启状态
./install.sh --no-launch       # 只安装/升级，不启动界面；仍会创建菜单入口和命令链接
./install.sh --no-menu         # 不自动创建/刷新应用菜单入口（可配合 --no-launch）
./install.sh --setup           # 即使已有配置也重新打开配置向导
```

**升级（已安装过）**：解压新版本包后再次运行 `./install.sh`（不需要写 `--target` 或 `--no-launch`）：

- 脚本会依次从应用菜单入口 `kylin-search.desktop`、`~/.local/bin/kylin-search` 链接、旧版目录 `~/apps/kylin-search` 自动检测已有安装；旧版安装保持原目录原地升级；
- 停止旧的守护进程/界面，把旧程序目录备份为 `<安装目录>.bak`，用新版本替换；
- 保留 `~/.config/kylin-search` 和 `~/.local/share/kylin-search` 里的配置、历史、保存的搜索和索引；
- 配置已存在时直接启动新版本界面，不再重复弹出配置向导（需要重新配置可加 `--setup`）；
- 升级后如需回退：`~/.local/opt/kylin-search/install.sh --rollback` 或在新包目录运行 `./install.sh --rollback`（会把 `.bak` 换回并保留当前版本作为新备份）。

**卸载**：

```bash
~/.local/opt/kylin-search/install.sh --uninstall   # 移除程序/备份/菜单/链接/自启，保留配置与数据
~/.local/opt/kylin-search/install.sh --purge       # 同上，并清理默认配置与数据目录
# 或在新包目录：./install.sh --uninstall [--purge]
```

以后想重新配置：界面菜单 **配置向导…**，或运行 `kylin-search --setup` / `./ksearchgui --setup`。

## 在麒麟上手动运行

先启动守护进程：

```bash
./ksearchd --root ~/bench/everything-corpus-500k \
    --data-dir ~/bench/ksearch-daemon-data \
    --socket /tmp/ksearchd-500k.sock &
```

再启动界面：

```bash
./ksearchgui --socket /tmp/ksearchd-500k.sock
```

- 普通启动：显示主窗口；
- `--hidden`：只驻留托盘（托盘可用时），按 `Ctrl+Alt+F` 或点击托盘图标显示；
- 默认 socket 是 `$XDG_RUNTIME_DIR/kylin-search.sock`，与守护进程默认值一致时可省略 `--socket`。

## 源码结构

- `src/main.cpp`：参数处理、自测模式和程序入口。
- `src/daemonclient.{h,cpp}`：Unix socket 客户端，发送 `SEARCH` 并解析 `HIT` 结果。
- `src/mainwindow.{h,cpp}`：主窗口、结果模型、筛选侧栏、历史、预览、文件操作、托盘、自启动、保存的搜索菜单、帮助对话框（`showHelp`）、打开/定位。
- `src/hotkey.{h,cpp}`：X11 `XGrabKey` 全局快捷键。
- `resources.qrc` + `docs/user-manual.html`：内嵌到程序内的中文使用手册（Qt 资源路径 `:/manual.html`）。
- `docker/Dockerfile`：Qt5 构建镜像。
- `src/configwizard.{h,cpp}`：配置向导对话框与 INI 读写。
- `icons/kylin-search.svg`：应用图标。
- `tests/smoke_gui_linux.sh`：无头冒烟测试。
- `tests/autostart_launch_linux.sh`：守护进程自启安装、单实例锁、界面自动拉起和后台查询测试。
- `tests/install_app_entry_linux.sh`：应用菜单入口/图标安装与卸载测试。
- `tests/setup_install_linux.sh`：`install.sh` 用户级安装/状态/自动升级/回滚/卸载/清理、`setup.sh` 兼容包装和图形安装启动器测试。
