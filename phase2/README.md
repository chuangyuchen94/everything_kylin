# 麒麟文件搜索：阶段 2 包（守护进程查询增强 + Qt5 界面）

本包包含三个可执行文件：

| 文件 | 作用 |
|---|---|
| `ksearchd` | 守护进程：快照、增量覆盖层、inotify、目录对账、查询引擎 |
| `ksearchctl` | 命令行客户端：`query`（旧快速接口）、`search`（新查询语法）、`status`、`reindex`、`shutdown` |
| `ksearchgui` | Qt5 图形界面 |

详细说明在 `docs/ksearchd.md` 和 `docs/ksearchgui.md`。

## 这一版新增

- **Qt5 界面**：搜索框直接输入查询表达式，结果表格显示名称/路径/大小/修改时间/来源；双击打开，右键打开、定位、复制路径/文件名；托盘、`Ctrl+Alt+F` 全局快捷键、用户级开机自启。
- **查询语法**：空格 AND、`|` OR、`!` NOT、括号、引号短语、通配符 `*` `?`，以及 `ext:`、`type:`、`size:`、`dm:`、`path:` 过滤。
- **目录结果**：基础快照里的目录和运行期间新建的目录都能被搜到；`type:dir` 可只搜目录。
- **Unicode 小写折叠**：有效 UTF-8 文件名按 Unicode 小写匹配（不做 NFC/NFD 规范化和完整 casefold 特例）。
- 界面和守护进程都同时包含阶段 1b 的快照复用、启动/周期目录对账。

**升级注意**：索引格式版本升到了 3，阶段 1b 的旧快照会被视为不兼容，新 `ksearchd` 首次启动会自动全量重建一次，不需要手工删文件。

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
./ksearchctl --socket /tmp/ksearchd-500k.sock search 'ext:pdf size:>1m' --limit 10

# 3. 启动界面
./ksearchgui --socket /tmp/ksearchd-500k.sock

# 4. 结束守护进程
./ksearchctl --socket /tmp/ksearchd-500k.sock shutdown
```

- 搜索框示例：`报告 ext:pdf`、`项目 | 方案`、`!草稿`、`type:dir 报告`、`size:>10m`、`path:项目`、`"alpha beta"`、`rep*.txt`；
- 全局快捷键默认 `Ctrl+Alt+F`；关闭窗口驻留托盘；“菜单 → 开机自动启动”只写 `~/.config/autostart/ksearchgui.desktop`；
- `ksearchgui` 启动时如果守护进程未运行，会自动拉起同目录/PATH 里的 `ksearchd`（`--no-launch-daemon` 可关闭；`--config` 可指定守护进程配置）；
- 守护进程可单独注册开机自启：`./ksearchd --config <配置> --install-autostart`，`--uninstall-autostart` 删除；同一数据目录有单实例锁，重复启动会立即退出；
- `ksearchgui` 依赖系统已有的 Qt5 5.12.x 运行库（`libQt5Core/Gui/Widgets`）和 libX11，目标麒麟已带 Qt 5.12.12。界面在 `ubuntu:20.04`（Qt 5.12.8、glibc 2.31）中构建，源码和 Docker 构建脚本在 `source/phase2/gui/`；
- 界面尚未在目标机验证 UKUI 主题、fcitx 输入和全局快捷键的最终表现，需要在麒麟桌面上实测。

## 自动测试

先把三个二进制放在同一个目录，再运行：

```bash
# 守护进程三套回归测试（临时目录，不访问真实数据）
bash tests/smoke_linux.sh
bash tests/snapshot_reconcile_linux.sh
bash tests/query_search_linux.sh

# 界面无头冒烟测试（需要 DISPLAY，或 xvfb-run，或 QT offscreen 插件）
bash tests/smoke_gui_linux.sh
bash tests/autostart_launch_linux.sh   # 自启、单实例锁、界面自动拉起、后台查询
```

## 已知边界

- 复杂表达式（布尔/通配符/过滤器）会扫描全部条目，简单单词走索引快速路径；结果同时有文件和目录时交替合并显示，可用 `type:file` / `type:dir` 限定；
- 没有正则、排序选项、预览面板、筛选侧栏和历史收藏；
- 目录结果不带大小/修改时间；
- 界面查询在 UI 线程同步执行，复杂查询可能短暂卡顿；
- 停机期间原地修改文件内容、不改文件名的情况，目录对账发现不了（运行期间由 inotify 覆盖）；
- 全局快捷键仅 X11；Wayland 下自动禁用；
- 详见 `docs/ksearchd.md`、`docs/ksearchgui.md`。

## 包内结构

```
kylin-search-phase2/
├── ksearchd / ksearchctl / ksearchgui
├── README.md
├── docs/{ksearchd.md, ksearchgui.md}
├── tests/{smoke_linux.sh, snapshot_reconcile_linux.sh, query_search_linux.sh, smoke_gui_linux.sh}
└── source/
    ├── phase1/ksearch/    # 守护进程源码、Cargo 工程、测试
    └── phase2/gui/        # Qt5 界面源码、CMake、Dockerfile、测试
```
