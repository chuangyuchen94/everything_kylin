#include "mainwindow.h"

#include "hotkey.h"
#include "queryworker.h"

#include <QAction>
#include <QApplication>
#include <QClipboard>
#include <QCloseEvent>
#include <QDateTime>
#include <QDesktopServices>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QFileInfo>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QIcon>
#include <QLabel>
#include <QLineEdit>
#include <QMenu>
#include <QMessageBox>
#include <QPainter>
#include <QProcess>
#include <QSignalBlocker>
#include <QStandardPaths>
#include <QThread>
#include <QStandardItemModel>
#include <QStatusBar>
#include <QTableView>
#include <QTextStream>
#include <QTimer>
#include <QToolButton>
#include <QUrl>
#include <QVBoxLayout>

namespace {
const int kMaxResults = 100;

QString humanSize(qint64 bytes)
{
    if (bytes < 0) return QStringLiteral("-");
    static const char *units[] = {"B", "KiB", "MiB", "GiB", "TiB"};
    double value = static_cast<double>(bytes);
    int unit = 0;
    while (value >= 1024.0 && unit < 4) {
        value /= 1024.0;
        ++unit;
    }
    if (unit == 0) {
        return QStringLiteral("%1 B").arg(bytes);
    }
    return QStringLiteral("%1 %2").arg(value, 0, 'f', 1).arg(QString::fromLatin1(units[unit]));
}

QString formatTime(qint64 nanos)
{
    if (nanos <= 0) return QStringLiteral("-");
    const qint64 msecs = nanos / 1000000;
    return QDateTime::fromMSecsSinceEpoch(msecs, Qt::LocalTime).toString(QStringLiteral("yyyy-MM-dd HH:mm"));
}

QIcon makeFallbackIcon()
{
    QPixmap pixmap(32, 32);
    pixmap.fill(Qt::transparent);
    QPainter painter(&pixmap);
    painter.setRenderHint(QPainter::Antialiasing, true);
    painter.setPen(Qt::NoPen);
    painter.setBrush(QColor(0x2d, 0x6c, 0xdf));
    painter.drawRoundedRect(2, 2, 28, 28, 7, 7);
    QPen pen(Qt::white);
    pen.setWidthF(2.2);
    pen.setCapStyle(Qt::RoundCap);
    painter.setPen(pen);
    painter.setBrush(Qt::NoBrush);
    painter.drawEllipse(QPointF(14, 14), 5.5, 5.5);
    painter.drawLine(QPointF(18.2, 18.2), QPointF(23.5, 23.5));
    return QIcon(pixmap);
}

QString desktopExecEscape(QString path)
{
    path.replace(QLatin1Char('\\'), QStringLiteral("\\\\"));
    path.replace(QLatin1Char('"'), QStringLiteral("\\\""));
    return path;
}
}

MainWindow::MainWindow(DaemonClient *client, bool enableHotkey, const GuiStartup &startup, QWidget *parent)
    : QMainWindow(parent)
    , m_client(client)
    , m_startup(startup)
{
    setWindowTitle(QStringLiteral("麒麟文件搜索"));
    resize(1040, 640);
    setMinimumSize(760, 420);

    buildUi();
    buildMenus();
    setupTray();

    m_queryThread = new QThread(this);
    m_worker = new QueryWorker(m_client->socketPath());
    m_worker->moveToThread(m_queryThread);
    connect(m_queryThread, &QThread::finished, m_worker, &QObject::deleteLater);
    connect(this, &MainWindow::queryRequested, m_worker, &QueryWorker::run, Qt::QueuedConnection);
    connect(m_worker, &QueryWorker::finished, this, &MainWindow::onQueryFinished, Qt::QueuedConnection);
    m_queryThread->start();

    m_daemonPollTimer = new QTimer(this);
    m_daemonPollTimer->setInterval(300);
    connect(m_daemonPollTimer, &QTimer::timeout, this, &MainWindow::pollDaemonStart);

    QString hotkeyNote;
    if (enableHotkey) {
        m_hotkey = new Hotkey(this);
        connect(m_hotkey, &Hotkey::activated, this, &MainWindow::showFromHotkey);
        QString error;
        if (m_hotkey->registerHotkey(&error)) {
            hotkeyNote = QStringLiteral(" · 全局快捷键 Ctrl+Alt+F");
        } else {
            hotkeyNote = QStringLiteral(" · 全局快捷键不可用：%1").arg(error);
        }
    }
    ensureDaemon();
    if (!m_daemonStarting) {
        m_status->setText(QStringLiteral("输入文件名即时搜索，最多显示 %1 条%2").arg(kMaxResults).arg(hotkeyNote));
    }
    m_search->setFocus();
}

MainWindow::~MainWindow()
{
    if (m_daemonPollTimer) {
        m_daemonPollTimer->stop();
    }
    if (m_queryThread) {
        m_queryThread->quit();
        m_queryThread->wait();
    }
}

bool MainWindow::daemonReady() const
{
    return !m_daemonStarting && m_client->canConnect();
}

void MainWindow::buildUi()
{
    auto *central = new QWidget(this);
    auto *outer = new QVBoxLayout(central);
    outer->setContentsMargins(12, 12, 12, 8);
    outer->setSpacing(8);

    auto *top = new QHBoxLayout();
    top->setSpacing(8);
    m_search = new QLineEdit(central);
    m_search->setPlaceholderText(QStringLiteral("输入文件名或查询条件，例如：报告 ext:pdf   项目 | 方案   !草稿"));
    m_search->setToolTip(QStringLiteral(
        "空格=同时满足，|=或者，!=排除，\"短语\"，通配符 * ?\n"
        "过滤：ext:pdf,docx  type:file,dir  size:>10m  dm:>=2026-01-01  path:work"));
    m_search->setClearButtonEnabled(true);
    m_search->setStyleSheet(QStringLiteral("QLineEdit { padding: 8px 10px; font-size: 16px; }"));
    m_menuButton = new QToolButton(central);
    m_menuButton->setText(QStringLiteral("菜单"));
    m_menuButton->setPopupMode(QToolButton::InstantPopup);
    top->addWidget(m_search, 1);
    top->addWidget(m_menuButton);
    outer->addLayout(top);

    m_model = new QStandardItemModel(0, 5, this);
    m_model->setHorizontalHeaderLabels(
        {QStringLiteral("名称"), QStringLiteral("路径"), QStringLiteral("大小"),
         QStringLiteral("修改时间"), QStringLiteral("来源")});

    m_table = new QTableView(central);
    m_table->setModel(m_model);
    m_table->setSelectionBehavior(QAbstractItemView::SelectRows);
    m_table->setSelectionMode(QAbstractItemView::SingleSelection);
    m_table->setEditTriggers(QAbstractItemView::NoEditTriggers);
    m_table->setAlternatingRowColors(true);
    m_table->setShowGrid(false);
    m_table->verticalHeader()->setVisible(false);
    m_table->verticalHeader()->setDefaultSectionSize(26);
    m_table->horizontalHeader()->setHighlightSections(false);
    m_table->horizontalHeader()->setStretchLastSection(false);
    m_table->setColumnWidth(0, 230);
    m_table->setColumnWidth(2, 90);
    m_table->setColumnWidth(3, 150);
    m_table->setColumnWidth(4, 64);
    m_table->horizontalHeader()->setSectionResizeMode(1, QHeaderView::Stretch);
    m_table->setContextMenuPolicy(Qt::CustomContextMenu);
    m_table->setStyleSheet(QStringLiteral(
        "QTableView { border: 1px solid #d0d0d0; }"
        "QTableView::item { padding: 2px 4px; }"));
    outer->addWidget(m_table, 1);

    setCentralWidget(central);
    m_status = new QLabel(this);
    statusBar()->addWidget(m_status, 1);

    m_debounce = new QTimer(this);
    m_debounce->setSingleShot(true);
    m_debounce->setInterval(60);
    connect(m_debounce, &QTimer::timeout, this, &MainWindow::requestQuery);
    connect(m_search, &QLineEdit::textChanged, this, [this]() {
        if (m_search->text().trimmed().isEmpty()) {
            m_debounce->stop();
            requestQuery();
        } else {
            m_debounce->start();
        }
    });
    connect(m_search, &QLineEdit::returnPressed, this, [this]() {
        m_debounce->stop();
        requestQuery();
    });
    connect(m_table, &QTableView::doubleClicked, this, &MainWindow::onDoubleClicked);
    connect(m_table, &QTableView::customContextMenuRequested, this, &MainWindow::onContextMenu);
}

void MainWindow::buildMenus()
{
    m_showAction = new QAction(QStringLiteral("显示主窗口"), this);
    connect(m_showAction, &QAction::triggered, this, &MainWindow::showFromHotkey);

    m_autostartAction = new QAction(QStringLiteral("开机自动启动"), this);
    m_autostartAction->setCheckable(true);
    m_autostartAction->setChecked(autostartEnabled());
    connect(m_autostartAction, &QAction::triggered, this, &MainWindow::toggleAutostart);

    m_quitAction = new QAction(QStringLiteral("退出"), this);
    connect(m_quitAction, &QAction::triggered, this, &MainWindow::quitApplication);

    auto *buttonMenu = new QMenu(this);
    buttonMenu->addAction(m_autostartAction);
    buttonMenu->addSeparator();
    buttonMenu->addAction(m_quitAction);
    m_menuButton->setMenu(buttonMenu);
}

void MainWindow::setupTray()
{
    m_trayAvailable = QSystemTrayIcon::isSystemTrayAvailable();
    if (!m_trayAvailable) {
        return;
    }
    QIcon icon = QIcon::fromTheme(QStringLiteral("system-search"));
    if (icon.isNull()) {
        icon = QIcon::fromTheme(QStringLiteral("edit-find"));
    }
    if (icon.isNull()) {
        icon = makeFallbackIcon();
    }
    qApp->setWindowIcon(icon);
    m_tray = new QSystemTrayIcon(icon, this);
    m_tray->setToolTip(QStringLiteral("麒麟文件搜索"));
    auto *menu = new QMenu(this);
    menu->addAction(m_showAction);
    menu->addSeparator();
    menu->addAction(m_autostartAction);
    menu->addAction(m_quitAction);
    m_tray->setContextMenu(menu);
    connect(m_tray, &QSystemTrayIcon::activated, this, &MainWindow::onTrayActivated);
    m_tray->show();
}

void MainWindow::setQueryAndRun(const QString &pattern)
{
    const QSignalBlocker blocker(m_search);
    m_search->setText(pattern);
    m_debounce->stop();
    runQuery();
}

void MainWindow::setQueryAsync(const QString &pattern)
{
    const QSignalBlocker blocker(m_search);
    m_search->setText(pattern);
    m_debounce->stop();
    requestQuery();
}

QString MainWindow::firstResultPath() const
{
    return m_results.isEmpty() ? QString() : m_results.first().path;
}

void MainWindow::runQuery()
{
    const QString pattern = m_search->text().trimmed();
    if (pattern.isEmpty()) {
        m_results.clear();
        m_model->removeRows(0, m_model->rowCount());
        m_status->setText(QStringLiteral("输入文件名即时搜索，最多显示 %1 条").arg(kMaxResults));
        return;
    }

    QElapsedTimer timer;
    timer.start();
    QVector<SearchResult> results;
    QString error;
    if (!m_client->search(pattern, kMaxResults, 0, &results, &error)) {
        m_results.clear();
        m_model->removeRows(0, m_model->rowCount());
        m_status->setText(QStringLiteral("查询失败：%1").arg(error));
        return;
    }
    m_results = results;
    populate();
    if (m_results.size() >= kMaxResults) {
        m_status->setText(QStringLiteral("显示前 %1 条结果 · %2 ms（达到上限，请继续细化关键字）")
                              .arg(m_results.size())
                              .arg(timer.elapsed()));
    } else {
        m_status->setText(QStringLiteral("找到 %1 条结果 · %2 ms")
                              .arg(m_results.size())
                              .arg(timer.elapsed()));
    }
}

void MainWindow::requestQuery()
{
    ++m_latestSequence;
    m_pendingQuery = m_search->text().trimmed();
    m_pending = true;
    dispatchPending();
}

void MainWindow::dispatchPending()
{
    if (!m_pending || m_queryInFlight) {
        return;
    }
    if (m_daemonStarting) {
        m_status->setText(QStringLiteral("正在启动索引服务（首次构建索引可能需要几秒）…"));
        return;
    }
    if (m_pendingQuery.isEmpty()) {
        m_pending = false;
        m_results.clear();
        m_model->removeRows(0, m_model->rowCount());
        m_status->setText(QStringLiteral("输入文件名即时搜索，最多显示 %1 条").arg(kMaxResults));
        return;
    }
    if (!m_client->canConnect()) {
        if (m_startup.autoLaunchDaemon) {
            ensureDaemon();
            if (m_daemonStarting) {
                m_status->setText(QStringLiteral("正在启动索引服务（首次构建索引可能需要几秒）…"));
                return;
            }
        }
        m_pending = false;
        m_results.clear();
        m_model->removeRows(0, m_model->rowCount());
        m_status->setText(QStringLiteral("查询失败：无法连接守护进程，请先启动 ksearchd"));
        return;
    }

    const quint64 sequence = m_latestSequence;
    const QString query = m_pendingQuery;
    m_pending = false;
    m_queryInFlight = true;
    m_status->setText(QStringLiteral("正在查询…"));
    emit queryRequested(sequence, query, kMaxResults);
}

void MainWindow::onQueryFinished(quint64 sequence, QVector<SearchResult> results, qint64 elapsedMs, QString error)
{
    m_queryInFlight = false;
    if (sequence == m_latestSequence) {
        if (!error.isEmpty()) {
            m_results.clear();
            m_model->removeRows(0, m_model->rowCount());
            m_status->setText(QStringLiteral("查询失败：%1").arg(error));
        } else {
            m_results = results;
            populate();
            if (m_results.size() >= kMaxResults) {
                m_status->setText(QStringLiteral("显示前 %1 条结果 · %2 ms（达到上限，请继续细化关键字）")
                                      .arg(m_results.size())
                                      .arg(elapsedMs));
            } else {
                m_status->setText(QStringLiteral("找到 %1 条结果 · %2 ms")
                                      .arg(m_results.size())
                                      .arg(elapsedMs));
            }
        }
    }
    dispatchPending();
}

void MainWindow::ensureDaemon()
{
    if (m_client->canConnect()) {
        if (m_daemonPollTimer) {
            m_daemonPollTimer->stop();
        }
        m_daemonStarting = false;
        return;
    }
    if (!m_startup.autoLaunchDaemon) {
        return;
    }
    QString daemon = m_startup.daemonPath;
    if (daemon.isEmpty()) {
        const QString sibling = QCoreApplication::applicationDirPath() + QStringLiteral("/ksearchd");
        if (QFileInfo(sibling).isExecutable()) {
            daemon = sibling;
        } else {
            daemon = QStandardPaths::findExecutable(QStringLiteral("ksearchd"));
        }
    }
    if (daemon.isEmpty() || !QFileInfo(daemon).isExecutable()) {
        m_status->setText(QStringLiteral("守护进程未运行，且找不到 ksearchd 可执行文件"));
        return;
    }
    QStringList args;
    if (!m_startup.daemonConfig.isEmpty() && QFileInfo::exists(m_startup.daemonConfig)) {
        args << QStringLiteral("--config") << m_startup.daemonConfig;
    }
    args << QStringLiteral("--socket") << m_client->socketPath();
    QProcess process;
    process.setProgram(daemon);
    process.setArguments(args);
    // 必须重定向标准流：否则守护进程会继承界面的 stdout/stderr，脚本里用 $(...) 捕获
    // 界面输出时会一直等到守护进程退出。
    process.setStandardInputFile(QProcess::nullDevice());
    process.setStandardOutputFile(QProcess::nullDevice());
    process.setStandardErrorFile(QProcess::nullDevice());
    qint64 daemonPid = 0;
    if (!process.startDetached(&daemonPid)) {
        m_status->setText(QStringLiteral("无法启动守护进程：%1").arg(daemon));
        return;
    }
    m_daemonStarting = true;
    m_daemonStartElapsed.restart();
    m_daemonPollTimer->start();
    m_status->setText(QStringLiteral("守护进程未运行，正在启动索引服务（首次构建索引可能需要几秒）…"));
}

void MainWindow::pollDaemonStart()
{
    if (m_client->canConnect()) {
        m_daemonStarting = false;
        m_daemonPollTimer->stop();
        m_status->setText(QStringLiteral("索引服务已就绪"));
        dispatchPending();
        return;
    }
    if (m_daemonStartElapsed.elapsed() > 60000) {
        m_daemonStarting = false;
        m_daemonPollTimer->stop();
        m_pending = false;
        m_status->setText(QStringLiteral("启动守护进程超时，请检查 ksearchd 是否可正常运行"));
    }
}

void MainWindow::populate()
{
    m_model->removeRows(0, m_model->rowCount());
    for (const SearchResult &result : m_results) {
        const QFileInfo info(result.path);
        const QString name = result.isDir ? info.fileName() + QLatin1Char('/') : info.fileName();
        auto *nameItem = new QStandardItem(name);
        nameItem->setToolTip(result.path);
        auto *pathItem = new QStandardItem(result.path);
        pathItem->setToolTip(result.path);
        auto *sizeItem = new QStandardItem(result.isDir ? QStringLiteral("目录") : humanSize(result.size));
        sizeItem->setTextAlignment(Qt::AlignRight | Qt::AlignVCenter);
        auto *timeItem = new QStandardItem(result.isDir ? QStringLiteral("-") : formatTime(result.mtimeNs));
        auto *sourceItem = new QStandardItem(result.fromDelta ? QStringLiteral("增量") : QStringLiteral("基础"));
        m_model->appendRow({nameItem, pathItem, sizeItem, timeItem, sourceItem});
    }
}

int MainWindow::selectedRow() const
{
    const QModelIndex index = m_table->currentIndex();
    if (!index.isValid()) {
        return -1;
    }
    const int row = index.row();
    return (row >= 0 && row < m_results.size()) ? row : -1;
}

void MainWindow::onDoubleClicked(const QModelIndex &index)
{
    const int row = index.row();
    if (row >= 0 && row < m_results.size()) {
        openPath(m_results.at(row).path);
    }
}

void MainWindow::onContextMenu(const QPoint &position)
{
    if (selectedRow() < 0) {
        return;
    }
    QMenu menu(this);
    menu.addAction(QStringLiteral("打开"), this, &MainWindow::openSelected);
    menu.addAction(QStringLiteral("打开所在文件夹"), this, &MainWindow::revealSelected);
    menu.addSeparator();
    menu.addAction(QStringLiteral("复制路径"), this, &MainWindow::copySelectedPath);
    menu.addAction(QStringLiteral("复制文件名"), this, &MainWindow::copySelectedName);
    menu.exec(m_table->viewport()->mapToGlobal(position));
}

void MainWindow::openSelected()
{
    const int row = selectedRow();
    if (row >= 0) {
        openPath(m_results.at(row).path);
    }
}

void MainWindow::revealSelected()
{
    const int row = selectedRow();
    if (row >= 0) {
        revealPath(m_results.at(row).path);
    }
}

void MainWindow::copySelectedPath()
{
    const int row = selectedRow();
    if (row >= 0) {
        QApplication::clipboard()->setText(m_results.at(row).path);
        statusBar()->showMessage(QStringLiteral("已复制路径"), 2000);
    }
}

void MainWindow::copySelectedName()
{
    const int row = selectedRow();
    if (row >= 0) {
        QApplication::clipboard()->setText(QFileInfo(m_results.at(row).path).fileName());
        statusBar()->showMessage(QStringLiteral("已复制文件名"), 2000);
    }
}

void MainWindow::openPath(const QString &path)
{
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(path))) {
        statusBar()->showMessage(QStringLiteral("无法打开：%1").arg(path), 4000);
    }
}

void MainWindow::revealPath(const QString &path)
{
    const QString gdbus = QStandardPaths::findExecutable(QStringLiteral("gdbus"));
    if (!gdbus.isEmpty()) {
        const QUrl url = QUrl::fromLocalFile(path);
        QProcess process;
        process.start(gdbus, {
            QStringLiteral("call"),
            QStringLiteral("--session"),
            QStringLiteral("--dest"), QStringLiteral("org.freedesktop.FileManager1"),
            QStringLiteral("--object-path"), QStringLiteral("/org/freedesktop/FileManager1"),
            QStringLiteral("--method"), QStringLiteral("org.freedesktop.FileManager1.ShowItems"),
            url.toString(QUrl::FullyEncoded),
            QString()
        });
        if (process.waitForStarted(800) && process.waitForFinished(1500)
            && process.exitStatus() == QProcess::NormalExit && process.exitCode() == 0) {
            return;
        }
    }
    const QString directory = QFileInfo(path).absolutePath();
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(directory))) {
        statusBar()->showMessage(QStringLiteral("无法打开所在文件夹"), 4000);
    }
}

void MainWindow::onTrayActivated(QSystemTrayIcon::ActivationReason reason)
{
    if (reason == QSystemTrayIcon::Trigger || reason == QSystemTrayIcon::DoubleClick) {
        showFromHotkey();
    }
}

void MainWindow::showFromHotkey()
{
    if (isMinimized()) {
        showNormal();
    } else {
        show();
    }
    raise();
    activateWindow();
    m_search->setFocus();
    m_search->selectAll();
}

void MainWindow::closeEvent(QCloseEvent *event)
{
    if (m_trayAvailable && !m_allowQuit) {
        event->ignore();
        hide();
    } else {
        event->accept();
    }
}

void MainWindow::toggleAutostart(bool enabled)
{
    const QString path = autostartFilePath();
    if (enabled) {
        QDir().mkpath(QFileInfo(path).absolutePath());
        QFile file(path);
        if (!file.open(QIODevice::WriteOnly | QIODevice::Truncate | QIODevice::Text)) {
            const QSignalBlocker blocker(m_autostartAction);
            m_autostartAction->setChecked(false);
            statusBar()->showMessage(QStringLiteral("无法写入自启配置：%1").arg(path), 5000);
            return;
        }
        const QString executable = desktopExecEscape(QCoreApplication::applicationFilePath());
        QTextStream stream(&file);
        stream.setCodec("UTF-8");
        stream << "[Desktop Entry]\n"
               << "Type=Application\n"
               << "Name=Kylin Search\n"
               << "Comment=Kylin file search\n"
               << "Exec=\"" << executable << "\" --hidden\n"
               << "Terminal=false\n"
               << "X-GNOME-Autostart-enabled=true\n";
        file.close();
        statusBar()->showMessage(QStringLiteral("已启用开机自动启动"), 3000);
    } else {
        QFile::remove(path);
        statusBar()->showMessage(QStringLiteral("已关闭开机自动启动"), 3000);
    }
}

QString MainWindow::autostartFilePath() const
{
    const QString config = QStandardPaths::writableLocation(QStandardPaths::ConfigLocation);
    return config + QStringLiteral("/autostart/ksearchgui.desktop");
}

bool MainWindow::autostartEnabled() const
{
    return QFile::exists(autostartFilePath());
}

void MainWindow::quitApplication()
{
    m_allowQuit = true;
    qApp->quit();
}
