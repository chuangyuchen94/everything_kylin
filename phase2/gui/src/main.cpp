#include "configwizard.h"
#include "daemonclient.h"
#include "mainwindow.h"

#include <QApplication>
#include <QDialog>
#include <QDir>
#include <QElapsedTimer>
#include <QFileInfo>
#include <QPixmap>
#include <QScrollBar>
#include <QStandardPaths>
#include <QStringList>
#include <QTextBrowser>
#include <QTextStream>

namespace {
const char *kUsage =
    "ksearchgui — 麒麟文件搜索 Qt5 界面\n"
    "\n"
    "用法:\n"
    "  ksearchgui [--socket <路径>] [--config <文件>] [--daemon <ksearchd路径>]\n"
    "             [--no-launch-daemon] [--hidden] [--setup]\n"
    "  ksearchgui --self-test [--socket <路径>] --pattern <查询文本> [--screenshot <png>]\n"
    "  ksearchgui --self-test-launch [--socket <路径>] [--config <文件>] [--daemon <路径>]\n"
    "             --pattern <查询文本> [--screenshot <png>]\n"
    "  ksearchgui --self-test-help [--screenshot <png>]\n"
    "\n"
    "默认 socket: $XDG_RUNTIME_DIR/kylin-search.sock\n"
    "  --hidden           启动后只驻留托盘，不显示主窗口\n"
    "  --config           守护进程未运行时启动它所用的配置文件；不传则使用默认配置（若存在）\n"
    "  --daemon           指定 ksearchd 路径；默认找同目录或 PATH 里的 ksearchd\n"
    "  --no-launch-daemon 不自动拉起守护进程\n"
    "  --setup            打开安装/首次配置引导向导（首次运行且没有配置文件时也会自动打开）\n"
    "  --self-test        不进入事件循环，执行一次查询检查界面模型并退出（不自动拉起守护）\n"
    "  --self-test-async  与 --self-test 类似，但走后台查询线程；需先有守护进程\n"
    "  --self-test-launch 与 --self-test 类似，但会先测试自动拉起守护进程；可与 --self-test-async 组合\n"
    "  --self-test-help   不进入事件循环，检查内嵌使用手册可加载、可跳转锚点并退出\n";

QString expandTilde(const QString &path)
{
    if (path == QStringLiteral("~")) {
        return QDir::homePath();
    }
    if (path.startsWith(QStringLiteral("~/"))) {
        return QDir::homePath() + path.mid(1);
    }
    return path;
}

QString defaultConfigPath()
{
    return QStandardPaths::writableLocation(QStandardPaths::ConfigLocation)
        + QStringLiteral("/kylin-search/config.ini");
}

bool waitForDaemon(MainWindow &window, int timeoutMs)
{
    QElapsedTimer timer;
    timer.start();
    while (!window.daemonReady() && timer.elapsed() < timeoutMs) {
        QCoreApplication::processEvents(QEventLoop::AllEvents, 100);
    }
    return window.daemonReady();
}
}

int main(int argc, char *argv[])
{
    QApplication::setAttribute(Qt::AA_EnableHighDpiScaling);
    QApplication::setAttribute(Qt::AA_UseHighDpiPixmaps);
    QApplication app(argc, argv);
    QCoreApplication::setApplicationName(QStringLiteral("ksearchgui"));
    QCoreApplication::setOrganizationName(QStringLiteral("KylinSearch"));
    qRegisterMetaType<QVector<SearchResult>>("QVector<SearchResult>");

    const QStringList args = QCoreApplication::arguments();
    QString socketPath;
    QString pattern;
    QString screenshotPath;
    QString configPath;
    QString daemonPath;
    bool hidden = false;
    bool selfTest = false;
    bool selfTestLaunch = false;
    bool selfTestAsync = false;
    bool selfTestHelp = false;
    bool noLaunch = false;
    bool setupMode = false;
    for (int i = 1; i < args.size(); ++i) {
        const QString &argument = args.at(i);
        if (argument == QStringLiteral("--help") || argument == QStringLiteral("-h")) {
            QTextStream(stdout) << kUsage;
            return 0;
        }
        if (argument == QStringLiteral("--hidden")) {
            hidden = true;
        } else if (argument == QStringLiteral("--self-test")) {
            selfTest = true;
        } else if (argument == QStringLiteral("--self-test-launch")) {
            selfTestLaunch = true;
        } else if (argument == QStringLiteral("--self-test-async")) {
            selfTestAsync = true;
            selfTest = true;
        } else if (argument == QStringLiteral("--self-test-help")) {
            selfTestHelp = true;
        } else if (argument == QStringLiteral("--no-launch-daemon")) {
            noLaunch = true;
        } else if (argument == QStringLiteral("--setup")) {
            setupMode = true;
        } else if (argument == QStringLiteral("--socket") && i + 1 < args.size()) {
            socketPath = args.at(++i);
        } else if (argument.startsWith(QStringLiteral("--socket="))) {
            socketPath = argument.mid(QStringLiteral("--socket=").size());
        } else if (argument == QStringLiteral("--pattern") && i + 1 < args.size()) {
            pattern = args.at(++i);
        } else if (argument.startsWith(QStringLiteral("--pattern="))) {
            pattern = argument.mid(QStringLiteral("--pattern=").size());
        } else if (argument == QStringLiteral("--screenshot") && i + 1 < args.size()) {
            screenshotPath = args.at(++i);
        } else if (argument.startsWith(QStringLiteral("--screenshot="))) {
            screenshotPath = argument.mid(QStringLiteral("--screenshot=").size());
        } else if (argument == QStringLiteral("--config") && i + 1 < args.size()) {
            configPath = args.at(++i);
        } else if (argument.startsWith(QStringLiteral("--config="))) {
            configPath = argument.mid(QStringLiteral("--config=").size());
        } else if (argument == QStringLiteral("--daemon") && i + 1 < args.size()) {
            daemonPath = args.at(++i);
        } else if (argument.startsWith(QStringLiteral("--daemon="))) {
            daemonPath = argument.mid(QStringLiteral("--daemon=").size());
        } else {
            QTextStream(stderr) << QStringLiteral("未知参数: %1\n%2").arg(argument, QString::fromUtf8(kUsage));
            return 2;
        }
    }

    if (socketPath.isEmpty()) {
        const QByteArray runtimeDir = qgetenv("XDG_RUNTIME_DIR");
        if (runtimeDir.isEmpty()) {
            QTextStream(stderr) << QStringLiteral("未设置 XDG_RUNTIME_DIR，请用 --socket 指定守护进程 socket\n");
            return 2;
        }
        socketPath = QString::fromLocal8Bit(runtimeDir) + QStringLiteral("/kylin-search.sock");
    }

    const QString effectiveConfigPath = !configPath.isEmpty()
        ? expandTilde(configPath)
        : defaultConfigPath();
    const bool configMissing = !QFileInfo::exists(effectiveConfigPath);
    if (!selfTest && !selfTestLaunch && !selfTestHelp && (setupMode || (!hidden && configMissing))) {
        SetupWizard wizard(effectiveConfigPath);
        if (wizard.exec() != QDialog::Accepted || !wizard.wasSaved()) {
            return 0;
        }
        if (configPath.isEmpty()) {
            configPath = effectiveConfigPath;
        }
    }

    QString daemonConfig;
    if (!configPath.isEmpty()) {
        daemonConfig = expandTilde(configPath);
    } else {
        const QString candidate = defaultConfigPath();
        if (QFileInfo::exists(candidate)) {
            daemonConfig = candidate;
        }
    }

    DaemonClient client(socketPath);

    GuiStartup startup;
    startup.daemonPath = daemonPath.isEmpty() ? QString() : expandTilde(daemonPath);
    startup.daemonConfig = daemonConfig;

    if (selfTestHelp) {
        startup.autoLaunchDaemon = false;
        MainWindow window(&client, false, startup);
        window.show();
        const bool invoked = QMetaObject::invokeMethod(&window, "showHelp", Qt::DirectConnection);
        QCoreApplication::processEvents();
        QDialog *dialog = window.findChild<QDialog *>();
        QTextBrowser *browser = dialog ? dialog->findChild<QTextBrowser *>() : nullptr;
        bool ok = invoked && dialog && browser;
        QString error;
        if (!ok) {
            error = QStringLiteral("帮助对话框或手册视图没有创建");
        } else if (!browser->toPlainText().contains(QStringLiteral("查询语法"))
                   || !browser->toPlainText().contains(QStringLiteral("内容搜索"))) {
            ok = false;
            error = QStringLiteral("内嵌手册内容没有加载");
        } else {
            browser->scrollToAnchor(QStringLiteral("syntax"));
            QCoreApplication::processEvents();
            if (browser->verticalScrollBar()->value() <= 0) {
                ok = false;
                error = QStringLiteral("手册目录锚点跳转无效");
            }
        }
        if (ok && !screenshotPath.isEmpty()) {
            const QPixmap pixmap = dialog->grab();
            if (!pixmap.save(screenshotPath)) {
                ok = false;
                error = QStringLiteral("无法保存帮助窗口截图");
            }
        }
        QTextStream out(stdout);
        out.setCodec("UTF-8");
        out << "help_loaded=" << (ok ? 1 : 0) << "\n";
        if (!ok) {
            QTextStream(stderr) << error << "\n";
        }
        out.flush();
        if (dialog) {
            dialog->close();
        }
        return ok ? 0 : 1;
    }

    if (selfTest || selfTestLaunch) {
        if (pattern.isEmpty()) {
            pattern = QStringLiteral("报告");
        }
        startup.autoLaunchDaemon = selfTestLaunch && !noLaunch;
        MainWindow window(&client, false, startup);
        if (selfTestLaunch && !waitForDaemon(window, 30000)) {
            QTextStream(stderr) << QStringLiteral("守护进程没有在 30 秒内就绪\n");
            return 1;
        }
        const bool asyncMode = selfTestAsync || selfTestLaunch;
        if (asyncMode) {
            window.setQueryAsync(pattern);
            QElapsedTimer queryTimer;
            queryTimer.start();
            while (!window.queryIdle() && queryTimer.elapsed() < 15000) {
                QCoreApplication::processEvents(QEventLoop::AllEvents, 50);
            }
            if (!window.queryIdle()) {
                QTextStream(stderr) << QStringLiteral("后台查询没有在 15 秒内完成\n");
                return 1;
            }
        } else {
            window.setQueryAndRun(pattern);
        }
        if (!screenshotPath.isEmpty()) {
            window.show();
            QCoreApplication::processEvents();
            const QPixmap pixmap = window.grab();
            if (!pixmap.save(screenshotPath)) {
                QTextStream(stderr) << QStringLiteral("无法保存截图: %1\n").arg(screenshotPath);
                return 1;
            }
            window.hide();
        }
        QTextStream out(stdout);
        out.setCodec("UTF-8");
        out << "count=" << window.resultCount() << "\n";
        out << "first=" << window.firstResultPath() << "\n";
        out.flush();
        return window.resultCount() > 0 ? 0 : 1;
    }

    startup.autoLaunchDaemon = !noLaunch;
    MainWindow window(&client, true, startup);
    if (hidden && window.trayAvailable()) {
        QTextStream(stderr) << QStringLiteral("[ksearchgui] 已启动并驻留托盘，按 Ctrl+Alt+F 显示\n");
    } else {
        window.show();
    }
    return app.exec();
}
