# ksearchgui：Qt5 界面

`ksearchgui` 是 `ksearchd` 的桌面界面，用 Qt5 Widgets 写成，面向麒麟 UKUI 的 X11 会话。

## 功能

- 搜索框：直接输入文件名或查询语法（空格 AND、`|` OR、`!` NOT、引号、通配符，以及 `ext:`、`type:`、`size:`、`dm:`、`path:`、`regex:`、`content:` 过滤），输入后 60 ms 去抖查询；
- 结果表格：名称、完整路径（中间省略，悬停看完整路径）、大小、修改时间、来源（基础/增量/导入）；目录行以 `/` 结尾，大小显示“目录”；点击列头可按该列排序（再点切换升/降序）；支持把结果行拖出为 `text/uri-list`；
- 双击打开文件；右键菜单：打开、打开所在文件夹、复制路径、复制文件名、属性、移到回收站、永久删除（二次确认）；移到回收站按 XDG Trash 规范写入 `files/` 与 `info/*.trashinfo`；
- **筛选侧栏**：左侧可设置类型（文件/目录）、扩展名、大小预设、修改时间预设，条件自动拼接到查询；可一键清除筛选；
- **最近搜索历史**：左侧显示最近 50 条查询（保存在 `~/.config/kylin-search/history.tsv`，可用环境变量 `KSEARCH_HISTORY_FILE` 覆盖），单击重跑，可清空；
- **预览面板**：右侧显示选中结果的名称/路径/大小/修改时间/来源，并通过守护进程 `PREVIEW` 协议显示内容索引中的归一化文本摘要（最多 1600 字符）；未建立内容索引时给出提示；
- 打开所在文件夹优先调用 `gdbus` 的 `org.freedesktop.FileManager1.ShowItems`，失败时退回 `xdg-open` 打开父目录；
- 全局快捷键 `Ctrl+Alt+F` 显示并聚焦搜索框（X11 抓键）；
- 系统托盘：点击显示主窗口，菜单提供“显示主窗口”“内容搜索覆盖范围…”“开机自动启动”“退出”；
- **内容搜索覆盖范围**：菜单/托盘“内容搜索覆盖范围…”读取守护进程状态，显示内容索引是否启用、覆盖目录、已索引类型、未索引类型（旧版 Office/WPS 等）、已索引/解析失败/跳过数量、配额占用、最近扫描错误和失败文件原因；未启用时给出 `[content]` 配置示例；
- **保存的搜索（与 CLI 共享）**：菜单“保存的搜索”读取 `$XDG_CONFIG_HOME/kylin-search/saved.tsv`（默认 `~/.config/kylin-search/saved.tsv`，可用环境变量 `KSEARCH_SAVED_FILE` 覆盖）；点击已保存项填入并执行；“保存当前搜索…”把当前查询写入同一文件，格式与 `ksearchctl saved` 一致；
- “开机自动启动”只写用户级 `~/.config/autostart/ksearchgui.desktop`，不写系统目录、不需要 root；
- 窗口关闭时驻留托盘（托盘不可用时直接退出）；`--hidden` 可在启动时只驻留托盘；
- **自动拉起守护进程**：启动时如果 socket 连不上，会自动在图形程序同目录或 PATH 里找 `ksearchd` 并后台启动它，轮询到就绪后再发查询；首次构建索引可能需要几秒。可以通过 `--daemon <路径>`、`--config <文件>`、`--no-launch-daemon` 控制；
- **后台查询线程**：查询在独立 QThread 中执行，界面不阻塞；输入变化时只保留最新请求，过期结果会被丢弃（同一时间只有一个在途查询）；
- **分页/加载更多**：初始显示 100 条，命中达到上限时“加载更多”按钮可用，每次把上限翻倍，最多 5,000 条；
- `--self-test` / `--self-test-async` / `--self-test-launch` 无头模式：不进入事件循环，执行一次查询检查结果模型（分别测试同步查询、后台查询线程、自动拉起守护进程+后台查询），可选 `--screenshot` 保存界面截图。

## 已知限制

- 查询只有一个后台线程，在途时不能强制取消；极端复杂的查询会让最新结果等待前一个查询结束（但界面不卡）；
- 收藏以“保存的搜索”（共享文件）实现；预览面板只显示属性与内容索引里的归一化文本前部，不做图片/富文本渲染；列排序只对当前已加载的结果排序，不会重新向守护进程请求全局排序（全局排序可用查询语法 `sort:size order:desc`）；
- 全局快捷键只支持 X11（目标机当前为 X11）；Wayland 下自动禁用并提示；
- 如果配置文件里自定义了 `socket`，启动界面时也要用相同的 `--socket` 连接（界面自动拉起守护进程时会把 `--socket` 传给守护进程，覆盖配置里的 socket）；
- 没有单实例保护，可以启动多个窗口，但守护进程本身是单实例；
- 运行依赖系统 Qt5 5.12.x 运行库（`libQt5Core/Gui/Widgets`）和 libX11；目标麒麟已带 Qt 5.12.12；
- 主题跟随 Qt/UKUI，没有自带图标主题回退到绘制图标；fcitx 输入法行为需要在目标机实测。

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

## 在麒麟上运行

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
- `src/mainwindow.{h,cpp}`：主窗口、结果模型、筛选侧栏、历史、预览、文件操作、托盘、自启动、保存的搜索菜单、打开/定位。
- `src/hotkey.{h,cpp}`：X11 `XGrabKey` 全局快捷键。
- `docker/Dockerfile`：Qt5 构建镜像。
- `tests/smoke_gui_linux.sh`：无头冒烟测试。
- `tests/autostart_launch_linux.sh`：守护进程自启安装、单实例锁、界面自动拉起和后台查询测试。
