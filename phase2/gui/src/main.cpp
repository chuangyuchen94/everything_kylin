#include "daemonclient.h"
#include "mainwindow.h"

#include <QApplication>
#include <QFileInfo>
#include <QPixmap>
#include <QStringList>
#include <QTextStream>

namespace {
const char *kUsage =
    "ksearchgui — 麒麟文件搜索 Qt5 界面\n"
    "\n"
    "用法:\n"
    "  ksearchgui [--socket <路径>] [--hidden]\n"
    "  ksearchgui --self-test [--socket <路径>] --pattern <查询文本> [--screenshot <png>]\n"
    "\n"
    "默认 socket: $XDG_RUNTIME_DIR/kylin-search.sock\n"
    "  --hidden      启动后只驻留托盘，不显示主窗口\n"
    "  --self-test   不进入事件循环，执行一次查询检查界面模型并退出（用于无头测试）\n";
}

int main(int argc, char *argv[])
{
    QApplication::setAttribute(Qt::AA_EnableHighDpiScaling);
    QApplication::setAttribute(Qt::AA_UseHighDpiPixmaps);
    QApplication app(argc, argv);
    QCoreApplication::setApplicationName(QStringLiteral("ksearchgui"));
    QCoreApplication::setOrganizationName(QStringLiteral("KylinSearch"));

    const QStringList args = QCoreApplication::arguments();
    QString socketPath;
    QString pattern;
    QString screenshotPath;
    bool hidden = false;
    bool selfTest = false;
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

    DaemonClient client(socketPath);

    if (selfTest) {
        if (pattern.isEmpty()) {
            pattern = QStringLiteral("报告");
        }
        MainWindow window(&client, false);
        window.setQueryAndRun(pattern);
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

    MainWindow window(&client, true);
    if (hidden && window.trayAvailable()) {
        if (QSystemTrayIcon::isSystemTrayAvailable()) {
            QTextStream(stderr) << QStringLiteral("[ksearchgui] 已启动并驻留托盘，按 Ctrl+Alt+F 显示\n");
        }
    } else {
        window.show();
    }
    return app.exec();
}
