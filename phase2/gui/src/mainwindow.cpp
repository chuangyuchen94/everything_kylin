#include "mainwindow.h"

#include "configwizard.h"
#include "hotkey.h"
#include "queryworker.h"

#include <QAction>
#include <algorithm>
#include <QApplication>
#include <QClipboard>
#include <QCloseEvent>
#include <QComboBox>
#include <QCoreApplication>
#include <QDate>
#include <QDialog>
#include <QDateTime>
#include <QDesktopServices>
#include <QDir>
#include <QElapsedTimer>
#include <QFile>
#include <QFileInfo>
#include <QFormLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QHeaderView>
#include <QIcon>
#include <QInputDialog>
#include <QItemSelectionModel>
#include <QKeySequence>
#include <QLabel>
#include <QLineEdit>
#include <QListWidget>
#include <QMap>
#include <QMenu>
#include <QMessageBox>
#include <QMimeData>
#include <QPainter>
#include <QProcess>
#include <QPushButton>
#include <QRegExp>
#include <QSignalBlocker>
#include <QSaveFile>
#include <QSet>
#include <QSplitter>
#include <QStandardPaths>
#include <QThread>
#include <QStandardItemModel>
#include <QStatusBar>
#include <QStyledItemDelegate>
#include <QStyleOptionViewItem>
#include <QTableView>
#include <QTextBrowser>
#include <QTextStream>
#include <QTimer>
#include <QToolButton>
#include <QUrl>
#include <QVBoxLayout>

namespace {
const int kInitialResults = 100;
const int kMaxResults = 5000;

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

struct SavedEntry {
    QString name;
    QString query;
};

QString savedSearchesPath()
{
    const QByteArray overridePath = qgetenv("KSEARCH_SAVED_FILE");
    if (!overridePath.isEmpty()) {
        return QString::fromLocal8Bit(overridePath);
    }
    const QByteArray xdgConfig = qgetenv("XDG_CONFIG_HOME");
    QString base;
    if (!xdgConfig.isEmpty()) {
        base = QString::fromLocal8Bit(xdgConfig);
    } else {
        base = QDir::homePath() + QStringLiteral("/.config");
    }
    return base + QStringLiteral("/kylin-search/saved.tsv");
}

QVector<SavedEntry> loadSavedSearches()
{
    QVector<SavedEntry> items;
    QFile file(savedSearchesPath());
    if (!file.open(QIODevice::ReadOnly | QIODevice::Text)) {
        return items;
    }
    QTextStream in(&file);
    in.setCodec("UTF-8");
    if (in.readLine() != QStringLiteral("KSSAVED 1")) {
        return items;
    }
    while (!in.atEnd()) {
        const QString line = in.readLine();
        if (line.trimmed().isEmpty()) {
            continue;
        }
        const QStringList fields = line.split(QLatin1Char('\t'));
        if (fields.size() != 2) {
            continue;
        }
        bool okName = false;
        bool okQuery = false;
        const QByteArray nameBytes = DaemonClient::hexDecode(fields.at(0).toLatin1(), &okName);
        const QByteArray queryBytes = DaemonClient::hexDecode(fields.at(1).toLatin1(), &okQuery);
        if (!okName || !okQuery) {
            continue;
        }
        SavedEntry entry;
        entry.name = QString::fromUtf8(nameBytes);
        entry.query = QString::fromUtf8(queryBytes);
        items.append(entry);
    }
    return items;
}

bool saveSavedSearches(const QVector<SavedEntry> &items)
{
    const QString path = savedSearchesPath();
    QDir().mkpath(QFileInfo(path).absolutePath());
    QSaveFile file(path);
    if (!file.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        return false;
    }
    QTextStream out(&file);
    out.setCodec("UTF-8");
    out << "KSSAVED 1\n";
    for (const SavedEntry &entry : items) {
        out << QString::fromLatin1(DaemonClient::hexEncode(entry.name.toUtf8())) << '\t'
            << QString::fromLatin1(DaemonClient::hexEncode(entry.query.toUtf8())) << '\n';
    }
    out.flush();
    return file.commit();
}

QString sourceLabel(const SearchResult &result)
{
    if (result.fromList) {
        return QStringLiteral("导入");
    }
    if (result.fromDelta) {
        return QStringLiteral("增量");
    }
    return QStringLiteral("基础");
}

QString configuredDataDir(const QString &configPath)
{
    AppConfig config;
    loadAppConfig(configPath, &config);
    for (const QString &rawLine : config.generalLines) {
        const QString line = rawLine.trimmed();
        if (line.isEmpty() || line.startsWith(QLatin1Char('#')) || line.startsWith(QLatin1Char(';'))) {
            continue;
        }
        const int equals = line.indexOf(QLatin1Char('='));
        if (equals <= 0) {
            continue;
        }
        const QString key = line.left(equals).trimmed().toLower();
        if (key != QStringLiteral("data_dir")) {
            continue;
        }
        QString value = line.mid(equals + 1).trimmed();
        if (value.size() >= 2
            && ((value.startsWith(QLatin1Char('"')) && value.endsWith(QLatin1Char('"')))
                || (value.startsWith(QLatin1Char('\'')) && value.endsWith(QLatin1Char('\''))))) {
            value = value.mid(1, value.size() - 2);
        }
        if (!value.isEmpty()) {
            return expandUserPath(value);
        }
    }
    const QByteArray xdgData = qgetenv("XDG_DATA_HOME");
    if (!xdgData.isEmpty()) {
        return QString::fromLocal8Bit(xdgData) + QStringLiteral("/kylin-search");
    }
    return QDir::homePath() + QStringLiteral("/.local/share/kylin-search");
}

QString historyFilePath()
{
    const QByteArray overridePath = qgetenv("KSEARCH_HISTORY_FILE");
    if (!overridePath.isEmpty()) {
        return QString::fromLocal8Bit(overridePath);
    }
    const QByteArray xdgConfig = qgetenv("XDG_CONFIG_HOME");
    QString base;
    if (!xdgConfig.isEmpty()) {
        base = QString::fromLocal8Bit(xdgConfig);
    } else {
        base = QDir::homePath() + QStringLiteral("/.config");
    }
    return base + QStringLiteral("/kylin-search/history.tsv");
}

QStringList loadHistory()
{
    QStringList items;
    QFile file(historyFilePath());
    if (!file.open(QIODevice::ReadOnly | QIODevice::Text)) {
        return items;
    }
    QTextStream in(&file);
    in.setCodec("UTF-8");
    if (in.readLine() != QStringLiteral("KSHISTORY 1")) {
        return items;
    }
    while (!in.atEnd()) {
        const QString line = in.readLine().trimmed();
        if (line.isEmpty()) {
            continue;
        }
        bool ok = false;
        const QByteArray bytes = DaemonClient::hexDecode(line.toLatin1(), &ok);
        if (ok) {
            items.append(QString::fromUtf8(bytes));
        }
    }
    return items;
}

bool saveHistory(const QStringList &items)
{
    const QString path = historyFilePath();
    QDir().mkpath(QFileInfo(path).absolutePath());
    QSaveFile file(path);
    if (!file.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        return false;
    }
    QTextStream out(&file);
    out.setCodec("UTF-8");
    out << "KSHISTORY 1\n";
    for (const QString &item : items) {
        out << QString::fromLatin1(DaemonClient::hexEncode(item.toUtf8())) << '\n';
    }
    out.flush();
    return file.commit();
}

bool movePathToTrash(const QString &path, QString *error)
{
    const QFileInfo info(path);
    if (!info.exists()) {
        if (error) *error = QStringLiteral("文件或目录不存在");
        return false;
    }
    QString dataHome = QString::fromLocal8Bit(qgetenv("XDG_DATA_HOME"));
    if (dataHome.isEmpty()) {
        dataHome = QDir::homePath() + QStringLiteral("/.local/share");
    }
    const QString filesDir = dataHome + QStringLiteral("/Trash/files");
    const QString infoDir = dataHome + QStringLiteral("/Trash/info");
    if (!QDir().mkpath(filesDir) || !QDir().mkpath(infoDir)) {
        if (error) *error = QStringLiteral("无法创建回收站目录");
        return false;
    }
    const QString baseName = info.fileName().isEmpty() ? QStringLiteral("item") : info.fileName();
    QString name = baseName;
    int counter = 1;
    while (QFileInfo::exists(filesDir + QLatin1Char('/') + name)
           || QFileInfo::exists(infoDir + QLatin1Char('/') + name + QStringLiteral(".trashinfo"))) {
        name = baseName + QLatin1Char('.') + QString::number(counter++);
    }
    const QString targetPath = filesDir + QLatin1Char('/') + name;
    const QString infoPath = infoDir + QLatin1Char('/') + name + QStringLiteral(".trashinfo");
    QFile infoFile(infoPath);
    if (!infoFile.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        if (error) *error = QStringLiteral("无法写入回收站信息文件");
        return false;
    }
    const QByteArray encodedPath = QUrl::toPercentEncoding(info.absoluteFilePath(), QByteArray("/"));
    QTextStream out(&infoFile);
    out.setCodec("UTF-8");
    out << "[Trash Info]\nPath=" << QString::fromLatin1(encodedPath) << '\n'
        << "DeletionDate=" << QDateTime::currentDateTime().toString(QStringLiteral("yyyy-MM-ddTHH:mm:ss"))
        << '\n';
    out.flush();
    infoFile.close();
    if (!QFile::rename(info.absoluteFilePath(), targetPath)) {
        bool copied = false;
        if (info.isFile()) {
            copied = QFile::copy(info.absoluteFilePath(), targetPath);
            if (copied) {
                QFile::remove(info.absoluteFilePath());
            }
        }
        if (!copied) {
            QFile::remove(infoPath);
            if (error) *error = QStringLiteral("无法移动到回收站（可能跨文件系统或权限不足）");
            return false;
        }
    }
    return true;
}

class ResultModel : public QStandardItemModel {
public:
    explicit ResultModel(QObject *parent = nullptr)
        : QStandardItemModel(parent) {}

    QStringList mimeTypes() const override
    {
        return {QStringLiteral("text/uri-list"), QStringLiteral("text/plain")};
    }

    QMimeData *mimeData(const QModelIndexList &indexes) const override
    {
        if (indexes.isEmpty()) {
            return nullptr;
        }
        QList<QUrl> urls;
        QStringList paths;
        QSet<int> rows;
        for (const QModelIndex &index : indexes) {
            const int row = index.row();
            if (row < 0 || rows.contains(row)) {
                continue;
            }
            rows.insert(row);
            QStandardItem *item = this->item(row, 0);
            if (!item) {
                continue;
            }
            const QString path = item->data(Qt::UserRole).toString();
            if (!path.isEmpty()) {
                urls.append(QUrl::fromLocalFile(path));
                paths.append(path);
            }
        }
        if (urls.isEmpty()) {
            return nullptr;
        }
        QMimeData *mime = new QMimeData();
        mime->setUrls(urls);
        mime->setText(paths.join(QLatin1Char('\n')));
        return mime;
    }
};

/// 路径列从右侧截断会丢掉最有区分度的目录尾部，这里改为中间省略，
/// 同时保留完整路径作为 tooltip。
class PathElideDelegate : public QStyledItemDelegate {
public:
    explicit PathElideDelegate(QObject *parent = nullptr)
        : QStyledItemDelegate(parent) {}

    void paint(QPainter *painter, const QStyleOptionViewItem &option, const QModelIndex &index) const override
    {
        QStyleOptionViewItem opt = option;
        initStyleOption(&opt, index);
        const QString fullText = opt.text;
        opt.text.clear();
        QStyle *style = opt.widget ? opt.widget->style() : QApplication::style();
        style->drawControl(QStyle::CE_ItemViewItem, &opt, painter, opt.widget);
        if (fullText.isEmpty()) {
            return;
        }
        const QRect textRect = style->subElementRect(QStyle::SE_ItemViewItemText, &opt, opt.widget);
        const QString elided = opt.fontMetrics.elidedText(fullText, Qt::ElideMiddle, textRect.width());
        painter->save();
        painter->setClipRect(textRect);
        painter->setFont(opt.font);
        painter->setPen(opt.palette.color(
            (opt.state & QStyle::State_Selected) ? QPalette::HighlightedText : QPalette::Text));
        painter->drawText(textRect, Qt::AlignLeft | Qt::AlignVCenter, elided);
        painter->restore();
    }
};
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
        m_status->setText(QStringLiteral("输入文件名即时搜索，先显示 %1 条，可加载更多%2").arg(kInitialResults).arg(hotkeyNote));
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
        "过滤：ext:pdf,docx  type:file,dir  size:>10m  dm:>=2026-01-01  path:work\n"
        "正则：regex:\"^报告.*\\\\.pdf$\"（含 | ! ( ) 或空格时请加双引号）\n"
        "内容：content:预算  或  content:\"年度 总结\"（需在配置 [content] 中启用内容索引）\n"
        "排序：sort:name|path|size|dm|type  order:asc|desc"));
    m_search->setClearButtonEnabled(true);
    m_search->setStyleSheet(QStringLiteral("QLineEdit { padding: 8px 10px; font-size: 16px; }"));
    m_moreButton = new QToolButton(central);
    m_moreButton->setText(QStringLiteral("加载更多"));
    m_moreButton->setToolTip(QStringLiteral("把显示上限翻倍（最多 %1 条）").arg(kMaxResults));
    m_moreButton->setEnabled(false);
    m_menuButton = new QToolButton(central);
    m_menuButton->setText(QStringLiteral("菜单"));
    m_menuButton->setPopupMode(QToolButton::InstantPopup);
    top->addWidget(m_search, 1);
    top->addWidget(m_moreButton);
    top->addWidget(m_menuButton);
    outer->addLayout(top);

    auto *mainSplitter = new QSplitter(Qt::Horizontal, central);

    auto *sidebar = new QWidget(mainSplitter);
    auto *sideLayout = new QVBoxLayout(sidebar);
    sideLayout->setContentsMargins(0, 0, 0, 0);
    sideLayout->setSpacing(8);

    auto *filterBox = new QGroupBox(QStringLiteral("筛选"), sidebar);
    auto *filterForm = new QFormLayout(filterBox);
    m_typeFilter = new QComboBox(filterBox);
    m_typeFilter->addItems({QStringLiteral("不限"), QStringLiteral("文件"), QStringLiteral("目录")});
    m_extFilter = new QLineEdit(filterBox);
    m_extFilter->setPlaceholderText(QStringLiteral("pdf,docx"));
    m_extFilter->setClearButtonEnabled(true);
    m_sizeFilter = new QComboBox(filterBox);
    m_sizeFilter->addItems({QStringLiteral("不限"), QStringLiteral("大于 1 MB"),
                            QStringLiteral("大于 10 MB"), QStringLiteral("大于 100 MB"),
                            QStringLiteral("小于 1 MB")});
    m_timeFilter = new QComboBox(filterBox);
    m_timeFilter->addItems({QStringLiteral("不限"), QStringLiteral("最近 7 天"),
                            QStringLiteral("最近 30 天"), QStringLiteral("今年")});
    filterForm->addRow(QStringLiteral("类型"), m_typeFilter);
    filterForm->addRow(QStringLiteral("扩展名"), m_extFilter);
    filterForm->addRow(QStringLiteral("大小"), m_sizeFilter);
    filterForm->addRow(QStringLiteral("修改时间"), m_timeFilter);
    auto *clearFilterButton = new QPushButton(QStringLiteral("清除筛选"), filterBox);
    filterForm->addRow(clearFilterButton);
    sideLayout->addWidget(filterBox);

    auto *historyBox = new QGroupBox(QStringLiteral("最近搜索"), sidebar);
    auto *historyLayout = new QVBoxLayout(historyBox);
    m_historyList = new QListWidget(historyBox);
    m_historyList->setToolTip(QStringLiteral("单击重新执行；最多保留 50 条"));
    historyLayout->addWidget(m_historyList, 1);
    auto *clearHistoryButton = new QPushButton(QStringLiteral("清空历史"), historyBox);
    historyLayout->addWidget(clearHistoryButton);
    sideLayout->addWidget(historyBox, 1);
    sidebar->setMinimumWidth(180);
    sidebar->setMaximumWidth(260);

    auto *contentSplitter = new QSplitter(Qt::Horizontal, mainSplitter);
    m_model = new ResultModel(this);
    m_model->setHorizontalHeaderLabels(
        {QStringLiteral("名称"), QStringLiteral("路径"), QStringLiteral("大小"),
         QStringLiteral("修改时间"), QStringLiteral("来源")});

    m_table = new QTableView(contentSplitter);
    m_table->setModel(m_model);
    m_table->setSelectionBehavior(QAbstractItemView::SelectRows);
    m_table->setSelectionMode(QAbstractItemView::ExtendedSelection);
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
    m_table->horizontalHeader()->setSectionsClickable(true);
    m_table->setItemDelegateForColumn(1, new PathElideDelegate(m_table));
    m_table->setContextMenuPolicy(Qt::CustomContextMenu);
    m_table->setDragEnabled(true);
    m_table->setDragDropMode(QAbstractItemView::DragOnly);
    m_table->setDefaultDropAction(Qt::CopyAction);
    m_table->setStyleSheet(QStringLiteral(
        "QTableView { border: 1px solid #d0d0d0; }"
        "QTableView::item { padding: 2px 4px; }"));
    contentSplitter->addWidget(m_table);

    m_preview = new QTextBrowser(contentSplitter);
    m_preview->setPlaceholderText(QStringLiteral("选择结果查看属性和内容摘要"));
    m_preview->setMinimumWidth(220);
    contentSplitter->addWidget(m_preview);
    contentSplitter->setStretchFactor(0, 3);
    contentSplitter->setStretchFactor(1, 1);

    mainSplitter->addWidget(sidebar);
    mainSplitter->addWidget(contentSplitter);
    mainSplitter->setStretchFactor(0, 0);
    mainSplitter->setStretchFactor(1, 1);
    outer->addWidget(mainSplitter, 1);

    setCentralWidget(central);
    m_status = new QLabel(this);
    statusBar()->addWidget(m_status, 1);

    m_debounce = new QTimer(this);
    m_debounce->setSingleShot(true);
    m_debounce->setInterval(60);
    connect(m_debounce, &QTimer::timeout, this, &MainWindow::requestQuery);
    m_historyTimer = new QTimer(this);
    m_historyTimer->setSingleShot(true);
    m_historyTimer->setInterval(1200);
    connect(m_historyTimer, &QTimer::timeout, this, [this]() {
        const QString raw = m_search->text().trimmed();
        if (!raw.isEmpty()) {
            addHistoryEntry(raw);
        }
    });
    connect(m_search, &QLineEdit::textEdited, this, [this](const QString &text) {
        if (text.trimmed().isEmpty()) {
            m_historyTimer->stop();
        } else {
            m_historyTimer->start();
        }
    });
    connect(m_search, &QLineEdit::textChanged, this, [this]() {
        m_requestedLimit = kInitialResults;
        if (effectiveQuery().isEmpty()) {
            m_debounce->stop();
            requestQuery();
        } else {
            m_debounce->start();
        }
    });
    connect(m_search, &QLineEdit::returnPressed, this, [this]() {
        m_debounce->stop();
        if (m_historyTimer) {
            m_historyTimer->stop();
        }
        addHistoryEntry(m_search->text().trimmed());
        requestQuery();
    });
    connect(m_moreButton, &QToolButton::clicked, this, &MainWindow::loadMore);
    connect(m_table->horizontalHeader(), &QHeaderView::sectionClicked, this, &MainWindow::onHeaderClicked);
    connect(m_table, &QTableView::doubleClicked, this, &MainWindow::onDoubleClicked);
    connect(m_table, &QTableView::customContextMenuRequested, this, &MainWindow::onContextMenu);
    connect(m_table->selectionModel(), &QItemSelectionModel::currentRowChanged, this,
            [this](const QModelIndex &, const QModelIndex &) { updatePreview(); });
    connect(m_table->selectionModel(), &QItemSelectionModel::selectionChanged, this,
            [this](const QItemSelection &, const QItemSelection &) { updatePreview(); });
    connect(m_typeFilter, static_cast<void (QComboBox::*)(int)>(&QComboBox::currentIndexChanged),
            this, [this](int) { onFiltersChanged(); });
    connect(m_sizeFilter, static_cast<void (QComboBox::*)(int)>(&QComboBox::currentIndexChanged),
            this, [this](int) { onFiltersChanged(); });
    connect(m_timeFilter, static_cast<void (QComboBox::*)(int)>(&QComboBox::currentIndexChanged),
            this, [this](int) { onFiltersChanged(); });
    connect(m_extFilter, &QLineEdit::textChanged, this, [this](const QString &) { onFiltersChanged(); });
    connect(clearFilterButton, &QPushButton::clicked, this, &MainWindow::clearFilters);
    connect(m_historyList, &QListWidget::itemClicked, this, &MainWindow::onHistoryClicked);
    connect(clearHistoryButton, &QPushButton::clicked, this, &MainWindow::clearHistory);
    refreshHistoryList();
}

void MainWindow::buildMenus()
{
    m_showAction = new QAction(QStringLiteral("显示主窗口"), this);
    connect(m_showAction, &QAction::triggered, this, &MainWindow::showFromHotkey);

    m_autostartAction = new QAction(QStringLiteral("开机自动启动"), this);
    m_autostartAction->setCheckable(true);
    m_autostartAction->setChecked(autostartEnabled());
    connect(m_autostartAction, &QAction::triggered, this, &MainWindow::toggleAutostart);

    m_contentCoverageAction = new QAction(QStringLiteral("内容搜索覆盖范围…"), this);
    connect(m_contentCoverageAction, &QAction::triggered, this, &MainWindow::showContentCoverage);

    m_configWizardAction = new QAction(QStringLiteral("配置向导…"), this);
    connect(m_configWizardAction, &QAction::triggered, this, &MainWindow::showConfigWizard);

    m_helpAction = new QAction(QStringLiteral("使用手册"), this);
    m_helpAction->setShortcut(QKeySequence(QStringLiteral("F1")));
    connect(m_helpAction, &QAction::triggered, this, &MainWindow::showHelp);

    m_quitAction = new QAction(QStringLiteral("退出"), this);
    connect(m_quitAction, &QAction::triggered, this, &MainWindow::quitApplication);

    auto *buttonMenu = new QMenu(this);
    m_savedMenu = buttonMenu->addMenu(QStringLiteral("保存的搜索"));
    connect(m_savedMenu, &QMenu::aboutToShow, this, [this]() { populateSavedMenu(); });
    populateSavedMenu();
    buttonMenu->addSeparator();
    buttonMenu->addAction(m_configWizardAction);
    buttonMenu->addAction(m_contentCoverageAction);
    QMenu *maintenanceMenu = buttonMenu->addMenu(QStringLiteral("维护"));
    maintenanceMenu->addAction(QStringLiteral("诊断状态…"), this, &MainWindow::showDiagnostics);
    maintenanceMenu->addAction(QStringLiteral("重置内容索引…"), this, &MainWindow::resetContentIndex);
    maintenanceMenu->addSeparator();
    maintenanceMenu->addAction(QStringLiteral("打开配置目录"), this, &MainWindow::openConfigDirectory);
    maintenanceMenu->addAction(QStringLiteral("打开数据目录"), this, &MainWindow::openDataDirectory);
    buttonMenu->addAction(m_autostartAction);
    QMenu *helpMenu = buttonMenu->addMenu(QStringLiteral("帮助"));
    helpMenu->addAction(m_helpAction);
    buttonMenu->addSeparator();
    buttonMenu->addAction(m_quitAction);
    m_menuButton->setMenu(buttonMenu);
}

QString MainWindow::configFilePath() const
{
    if (!m_startup.daemonConfig.isEmpty()) {
        return m_startup.daemonConfig;
    }
    const QByteArray xdgConfig = qgetenv("XDG_CONFIG_HOME");
    QString base;
    if (!xdgConfig.isEmpty()) {
        base = QString::fromLocal8Bit(xdgConfig);
    } else {
        base = QDir::homePath() + QStringLiteral("/.config");
    }
    return base + QStringLiteral("/kylin-search/config.ini");
}

void MainWindow::showConfigWizard()
{
    const QString path = configFilePath();
    ConfigWizard wizard(path, this);
    if (wizard.exec() != QDialog::Accepted || !wizard.wasSaved()) {
        return;
    }
    if (m_client->canConnect()) {
        QString reloadError;
        if (m_client->reloadConfig(&reloadError)) {
            QMessageBox::information(
                this,
                QStringLiteral("配置已保存"),
                QStringLiteral("配置已保存并热重载生效。\n%1").arg(path));
            if (!effectiveQuery().isEmpty()) {
                requestQuery();
            }
            return;
        }
    }
    const QString savedMessage = QStringLiteral("配置已保存到：\n%1\n\n重启守护进程后生效。").arg(path);
    if (!m_startup.autoLaunchDaemon) {
        QMessageBox::information(this, QStringLiteral("配置向导"),
                                 savedMessage + QStringLiteral("\n请手动重启 ksearchd。"));
        return;
    }
    const QMessageBox::StandardButton answer = QMessageBox::question(
        this,
        QStringLiteral("配置已保存"),
        savedMessage + QStringLiteral("\n现在重启守护进程吗？"),
        QMessageBox::Yes | QMessageBox::No,
        QMessageBox::Yes);
    if (answer == QMessageBox::Yes) {
        restartDaemon();
    }
}

void MainWindow::restartDaemon()
{
    m_status->setText(QStringLiteral("正在重启守护进程…"));
    m_debounce->stop();
    if (m_client->canConnect()) {
        QString error;
        if (!m_client->shutdown(&error)) {
            m_status->setText(QStringLiteral("停止守护进程失败：%1").arg(error));
            return;
        }
        QElapsedTimer timer;
        timer.start();
        while (timer.elapsed() < 5000 && m_client->canConnect()) {
            QCoreApplication::processEvents(QEventLoop::ExcludeUserInputEvents, 50);
            QThread::msleep(20);
        }
    }
    ensureDaemon();
    if (m_daemonStarting) {
        m_status->setText(QStringLiteral("配置已保存，守护进程正在启动（首次扫描内容可能需要几秒）…"));
        if (!effectiveQuery().isEmpty()) {
            requestQuery();
        }
    } else if (m_client->canConnect()) {
        m_status->setText(QStringLiteral("配置已保存，守护进程已重启"));
        if (!effectiveQuery().isEmpty()) {
            requestQuery();
        }
    } else {
        m_status->setText(QStringLiteral("配置已保存，请手动重启守护进程"));
    }
}

void MainWindow::showContentCoverage()
{
    QStringList lines;
    QString error;
    if (!m_client->status(&lines, &error)) {
        QMessageBox::warning(this, QStringLiteral("内容搜索覆盖范围"),
                             QStringLiteral("无法读取守护进程状态：%1").arg(error));
        return;
    }
    QMap<QString, QString> values;
    QMap<int, QString> contentDirs;
    QMap<int, QString> errorPaths;
    QMap<int, QString> errorReasons;
    for (const QString &line : lines) {
        const int separator = line.indexOf(QLatin1Char('='));
        if (separator <= 0) {
            continue;
        }
        const QString key = line.left(separator);
        const QString value = line.mid(separator + 1);
        if (key.startsWith(QStringLiteral("content_dir[")) && key.endsWith(QStringLiteral("].path"))) {
            const QString middle = key.mid(QStringLiteral("content_dir[").size());
            const int close = middle.indexOf(QLatin1Char(']'));
            bool ok = false;
            const int index = middle.left(close).toInt(&ok);
            if (ok) {
                contentDirs.insert(index, value);
            }
            continue;
        }
        if (key.startsWith(QStringLiteral("content_error["))) {
            const QString middle = key.mid(QStringLiteral("content_error[").size());
            const int close = middle.indexOf(QLatin1Char(']'));
            bool ok = false;
            const int index = middle.left(close).toInt(&ok);
            if (ok) {
                if (key.endsWith(QStringLiteral("].path"))) {
                    errorPaths.insert(index, value);
                } else if (key.endsWith(QStringLiteral("].reason"))) {
                    errorReasons.insert(index, value);
                }
            }
            continue;
        }
        values.insert(key, value);
    }
    QString text;
    if (values.value(QStringLiteral("content_enabled")) != QStringLiteral("true")) {
        text = QStringLiteral("内容搜索未启用。\n\n"
                              "在 ~/.config/kylin-search/config.ini 中添加后重启 ksearchd：\n\n"
                              "[content]\n"
                              "enabled = true\n"
                              "dir = ~/文档\n\n"
                              "启用后可用搜索框语法 content:关键词 或 content:\"短语\"。");
    } else {
        text += QStringLiteral("状态：%1\n")
                    .arg(values.value(QStringLiteral("content_scanning")) == QStringLiteral("true")
                             ? QStringLiteral("正在扫描")
                             : QStringLiteral("空闲"));
        text += QStringLiteral("已索引文档：%1（解析失败：%2，跳过：%3）\n")
                    .arg(values.value(QStringLiteral("content_indexed"), QStringLiteral("0")))
                    .arg(values.value(QStringLiteral("content_errors"), QStringLiteral("0")))
                    .arg(values.value(QStringLiteral("content_skipped"), QStringLiteral("0")));
        text += QStringLiteral("已索引类型：%1\n")
                    .arg(values.value(QStringLiteral("content_types")));
        text += QStringLiteral("未索引类型（首期不支持）：%1\n")
                    .arg(values.value(QStringLiteral("content_unsupported_types")));
        text += QStringLiteral("配额占用：%1 / %2 字节\n")
                    .arg(values.value(QStringLiteral("content_used_bytes"), QStringLiteral("0")))
                    .arg(values.value(QStringLiteral("content_quota_bytes"), QStringLiteral("0")));
        text += QStringLiteral("覆盖目录：\n");
        if (contentDirs.isEmpty()) {
            text += QStringLiteral("  （无）\n");
        } else {
            for (auto it = contentDirs.constBegin(); it != contentDirs.constEnd(); ++it) {
                text += QStringLiteral("  %1\n").arg(it.value());
            }
        }
        if (!errorPaths.isEmpty()) {
            text += QStringLiteral("最近解析失败：\n");
            for (auto it = errorPaths.constBegin(); it != errorPaths.constEnd(); ++it) {
                text += QStringLiteral("  %1：%2\n")
                            .arg(it.value(), errorReasons.value(it.key()));
            }
        }
        const QString lastError = values.value(QStringLiteral("content_last_error"));
        if (!lastError.isEmpty()) {
            text += QStringLiteral("最近扫描错误：%1\n").arg(lastError);
        }
        text += QStringLiteral("\n搜索框语法：content:关键词 或 content:\"短语\"");
    }
    QMessageBox::information(this, QStringLiteral("内容搜索覆盖范围"), text);
}

void MainWindow::populateSavedMenu()
{
    if (!m_savedMenu) {
        return;
    }
    m_savedMenu->clear();
    const QVector<SavedEntry> items = loadSavedSearches();
    for (const SavedEntry &entry : items) {
        QAction *action = m_savedMenu->addAction(entry.name);
        action->setToolTip(entry.query);
        const QString query = entry.query;
        connect(action, &QAction::triggered, this, [this, query]() { setQueryAndRun(query); });
    }
    if (!items.isEmpty()) {
        m_savedMenu->addSeparator();
    }
    QAction *saveAction = m_savedMenu->addAction(QStringLiteral("保存当前搜索…"));
    connect(saveAction, &QAction::triggered, this, &MainWindow::saveCurrentSearch);
    m_savedMenu->addSeparator();
    QAction *manageAction = m_savedMenu->addAction(QStringLiteral("管理保存的搜索…"));
    connect(manageAction, &QAction::triggered, this, &MainWindow::manageSavedSearches);
}

void MainWindow::saveCurrentSearch()
{
    const QString query = m_search->text().trimmed();
    if (query.isEmpty()) {
        m_status->setText(QStringLiteral("当前没有可保存的搜索"));
        return;
    }
    bool ok = false;
    const QString name = QInputDialog::getText(this, QStringLiteral("保存搜索"),
                                               QStringLiteral("名称："), QLineEdit::Normal,
                                               query.left(32), &ok).trimmed();
    if (!ok || name.isEmpty()) {
        return;
    }
    if (name.size() > 128) {
        m_status->setText(QStringLiteral("名称不能超过 128 个字符"));
        return;
    }
    QVector<SavedEntry> items = loadSavedSearches();
    bool updated = false;
    for (SavedEntry &entry : items) {
        if (entry.name == name) {
            entry.query = query;
            updated = true;
            break;
        }
    }
    if (!updated) {
        SavedEntry entry;
        entry.name = name;
        entry.query = query;
        items.append(entry);
    }
    if (!saveSavedSearches(items)) {
        m_status->setText(QStringLiteral("保存搜索失败：无法写入 %1").arg(savedSearchesPath()));
        return;
    }
    m_status->setText(QStringLiteral("已保存搜索：%1").arg(name));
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
    menu->addAction(m_configWizardAction);
    menu->addAction(m_contentCoverageAction);
    menu->addAction(m_autostartAction);
    menu->addAction(m_helpAction);
    menu->addAction(m_quitAction);
    m_tray->setContextMenu(menu);
    connect(m_tray, &QSystemTrayIcon::activated, this, &MainWindow::onTrayActivated);
    m_tray->show();
}

void MainWindow::setQueryAndRun(const QString &pattern)
{
    const QSignalBlocker blocker(m_search);
    resetFilterControls();
    m_search->setText(pattern);
    m_debounce->stop();
    if (m_historyTimer) {
        m_historyTimer->stop();
    }
    if (!pattern.trimmed().isEmpty()) {
        addHistoryEntry(pattern.trimmed());
    }
    m_requestedLimit = kInitialResults;
    runQuery();
}

void MainWindow::setQueryAsync(const QString &pattern)
{
    const QSignalBlocker blocker(m_search);
    resetFilterControls();
    m_search->setText(pattern);
    m_debounce->stop();
    if (m_historyTimer) {
        m_historyTimer->stop();
    }
    m_requestedLimit = kInitialResults;
    requestQuery();
}

QString MainWindow::firstResultPath() const
{
    return m_results.isEmpty() ? QString() : m_results.first().path;
}

void MainWindow::runQuery()
{
    const QString pattern = effectiveQuery();
    if (pattern.isEmpty()) {
        m_results.clear();
        m_model->removeRows(0, m_model->rowCount());
        if (m_preview) {
            m_preview->clear();
        }
        m_status->setText(QStringLiteral("输入文件名即时搜索，先显示 %1 条，可加载更多").arg(kInitialResults));
        updateMoreButton();
        return;
    }

    QElapsedTimer timer;
    timer.start();
    QVector<SearchResult> results;
    QString error;
    if (!m_client->search(pattern, m_requestedLimit, 0, &results, &error)) {
        m_results.clear();
        m_model->removeRows(0, m_model->rowCount());
        if (m_preview) {
            m_preview->clear();
        }
        m_status->setText(QStringLiteral("查询失败：%1").arg(error));
        updateMoreButton();
        return;
    }
    m_results = results;
    populate();
    if (m_results.size() >= m_requestedLimit) {
        if (m_requestedLimit >= kMaxResults) {
            m_status->setText(QStringLiteral("显示前 %1 条结果 · %2 ms（已达单次上限 %3，请细化关键字）")
                                  .arg(m_results.size())
                                  .arg(timer.elapsed())
                                  .arg(kMaxResults));
        } else {
            m_status->setText(QStringLiteral("显示前 %1 条结果 · %2 ms（点击“加载更多”扩大范围）")
                                  .arg(m_results.size())
                                  .arg(timer.elapsed()));
        }
    } else {
        m_status->setText(QStringLiteral("找到 %1 条结果 · %2 ms")
                              .arg(m_results.size())
                              .arg(timer.elapsed()));
    }
    updateMoreButton();
}

void MainWindow::requestQuery()
{
    ++m_latestSequence;
    m_pendingQuery = effectiveQuery();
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
        if (m_preview) {
            m_preview->clear();
        }
        m_status->setText(QStringLiteral("输入文件名即时搜索，先显示 %1 条，可加载更多").arg(kInitialResults));
        updateMoreButton();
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
        if (m_preview) {
            m_preview->clear();
        }
        m_status->setText(QStringLiteral("查询失败：无法连接守护进程，请先启动 ksearchd"));
        updateMoreButton();
        return;
    }

    const quint64 sequence = m_latestSequence;
    const QString query = m_pendingQuery;
    m_pending = false;
    m_queryInFlight = true;
    m_status->setText(QStringLiteral("正在查询…"));
    updateMoreButton();
    emit queryRequested(sequence, query, m_requestedLimit);
}

void MainWindow::onQueryFinished(quint64 sequence, QVector<SearchResult> results, qint64 elapsedMs, QString error)
{
    m_queryInFlight = false;
    if (sequence == m_latestSequence) {
        if (!error.isEmpty()) {
            m_results.clear();
            m_model->removeRows(0, m_model->rowCount());
            if (m_preview) {
                m_preview->clear();
            }
            m_status->setText(QStringLiteral("查询失败：%1").arg(error));
        } else {
            m_results = results;
            populate();
            if (m_results.size() >= m_requestedLimit) {
                if (m_requestedLimit >= kMaxResults) {
                    m_status->setText(QStringLiteral("显示前 %1 条结果 · %2 ms（已达单次上限 %3，请细化关键字）")
                                          .arg(m_results.size())
                                          .arg(elapsedMs)
                                          .arg(kMaxResults));
                } else {
                    m_status->setText(QStringLiteral("显示前 %1 条结果 · %2 ms（点击“加载更多”扩大范围）")
                                          .arg(m_results.size())
                                          .arg(elapsedMs));
                }
            } else {
                m_status->setText(QStringLiteral("找到 %1 条结果 · %2 ms")
                                      .arg(m_results.size())
                                      .arg(elapsedMs));
            }
        }
    }
    updateMoreButton();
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
    sortResults();
    m_model->removeRows(0, m_model->rowCount());
    for (const SearchResult &result : m_results) {
        const QFileInfo info(result.path);
        const QString name = result.isDir ? info.fileName() + QLatin1Char('/') : info.fileName();
        auto *nameItem = new QStandardItem(name);
        nameItem->setToolTip(result.path);
        nameItem->setData(result.path, Qt::UserRole);
        auto *pathItem = new QStandardItem(result.path);
        pathItem->setToolTip(result.path);
        auto *sizeItem = new QStandardItem(result.isDir ? QStringLiteral("目录") : humanSize(result.size));
        sizeItem->setTextAlignment(Qt::AlignRight | Qt::AlignVCenter);
        auto *timeItem = new QStandardItem(result.isDir ? QStringLiteral("-") : formatTime(result.mtimeNs));
        auto *sourceItem = new QStandardItem(sourceLabel(result));
        m_model->appendRow({nameItem, pathItem, sizeItem, timeItem, sourceItem});
    }
    if (m_preview) {
        m_preview->clear();
    }
}

void MainWindow::sortResults()
{
    if (m_sortColumn < 0) {
        return;
    }
    const int column = m_sortColumn;
    const bool ascending = m_sortOrder == Qt::AscendingOrder;
    std::stable_sort(m_results.begin(), m_results.end(),
                     [column, ascending](const SearchResult &a, const SearchResult &b) {
        int cmp = 0;
        switch (column) {
        case 0:
            cmp = QString::compare(QFileInfo(a.path).fileName(), QFileInfo(b.path).fileName(),
                                   Qt::CaseInsensitive);
            break;
        case 1:
            cmp = QString::compare(a.path, b.path, Qt::CaseInsensitive);
            break;
        case 2: {
            const qint64 ka = a.isDir ? -1 : static_cast<qint64>(a.size);
            const qint64 kb = b.isDir ? -1 : static_cast<qint64>(b.size);
            cmp = (ka < kb) ? -1 : (ka > kb) ? 1 : 0;
            break;
        }
        case 3:
            cmp = (a.mtimeNs < b.mtimeNs) ? -1 : (a.mtimeNs > b.mtimeNs) ? 1 : 0;
            break;
        default: {
            const int ka = a.fromList ? 2 : (a.fromDelta ? 1 : 0);
            const int kb = b.fromList ? 2 : (b.fromDelta ? 1 : 0);
            cmp = ka - kb;
            break;
        }
        }
        if (cmp == 0) {
            cmp = QString::compare(a.path, b.path, Qt::CaseSensitive);
        }
        return ascending ? cmp < 0 : cmp > 0;
    });
}

void MainWindow::onHeaderClicked(int column)
{
    if (m_sortColumn == column) {
        m_sortOrder = (m_sortOrder == Qt::AscendingOrder) ? Qt::DescendingOrder : Qt::AscendingOrder;
    } else {
        m_sortColumn = column;
        m_sortOrder = Qt::AscendingOrder;
    }
    m_table->horizontalHeader()->setSortIndicator(column, m_sortOrder);
    m_table->horizontalHeader()->setSortIndicatorShown(true);
    populate();
}

void MainWindow::loadMore()
{
    if (m_requestedLimit >= kMaxResults) {
        return;
    }
    m_requestedLimit = qMin(m_requestedLimit * 2, kMaxResults);
    requestQuery();
}

void MainWindow::updateMoreButton()
{
    if (!m_moreButton) {
        return;
    }
    const bool canLoadMore = !m_queryInFlight && !m_daemonStarting
        && m_results.size() >= m_requestedLimit && m_requestedLimit < kMaxResults;
    m_moreButton->setEnabled(canLoadMore);
}

QVector<int> MainWindow::selectedRows() const
{
    QSet<int> uniqueRows;
    if (m_table && m_table->selectionModel()) {
        const QModelIndexList indexes = m_table->selectionModel()->selectedRows();
        for (const QModelIndex &index : indexes) {
            const int row = index.row();
            if (row >= 0 && row < m_results.size()) {
                uniqueRows.insert(row);
            }
        }
    }
    if (uniqueRows.isEmpty()) {
        const QModelIndex index = m_table->currentIndex();
        if (index.isValid()) {
            const int row = index.row();
            if (row >= 0 && row < m_results.size()) {
                uniqueRows.insert(row);
            }
        }
    }
    QList<int> sorted = uniqueRows.values();
    std::sort(sorted.begin(), sorted.end());
    QVector<int> rows;
    rows.reserve(sorted.size());
    for (int row : sorted) {
        rows.append(row);
    }
    return rows;
}

int MainWindow::selectedRow() const
{
    const QVector<int> rows = selectedRows();
    return rows.isEmpty() ? -1 : rows.first();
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
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        return;
    }
    QMenu menu(this);
    if (rows.size() == 1) {
        menu.addAction(QStringLiteral("打开"), this, &MainWindow::openSelected);
        menu.addAction(QStringLiteral("打开所在文件夹"), this, &MainWindow::revealSelected);
        menu.addSeparator();
        menu.addAction(QStringLiteral("复制路径"), this, &MainWindow::copySelectedPath);
        menu.addAction(QStringLiteral("复制文件名"), this, &MainWindow::copySelectedName);
        menu.addSeparator();
        menu.addAction(QStringLiteral("属性"), this, &MainWindow::showProperties);
        menu.addAction(QStringLiteral("移到回收站"), this, &MainWindow::moveSelectedToTrash);
        menu.addAction(QStringLiteral("永久删除"), this, &MainWindow::deleteSelectedPermanently);
    } else {
        menu.addAction(QStringLiteral("复制 %1 个路径").arg(rows.size()), this, &MainWindow::copySelectedPath);
        menu.addAction(QStringLiteral("复制 %1 个文件名").arg(rows.size()), this, &MainWindow::copySelectedName);
        menu.addSeparator();
        menu.addAction(QStringLiteral("属性（%1 项）").arg(rows.size()), this, &MainWindow::showProperties);
        menu.addAction(QStringLiteral("移到回收站（%1 项）").arg(rows.size()), this, &MainWindow::moveSelectedToTrash);
        menu.addAction(QStringLiteral("永久删除（%1 项）").arg(rows.size()), this, &MainWindow::deleteSelectedPermanently);
    }
    menu.exec(m_table->viewport()->mapToGlobal(position));
}

void MainWindow::openSelected()
{
    const QVector<int> rows = selectedRows();
    if (rows.size() == 1) {
        openPath(m_results.at(rows.first()).path);
    }
}

void MainWindow::revealSelected()
{
    const QVector<int> rows = selectedRows();
    if (rows.size() == 1) {
        revealPath(m_results.at(rows.first()).path);
    }
}

void MainWindow::copySelectedPath()
{
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        return;
    }
    QStringList paths;
    for (int row : rows) {
        paths.append(m_results.at(row).path);
    }
    QApplication::clipboard()->setText(paths.join(QLatin1Char('\n')));
    statusBar()->showMessage(QStringLiteral("已复制 %1 个路径").arg(paths.size()), 2000);
}

void MainWindow::copySelectedName()
{
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        return;
    }
    QStringList names;
    for (int row : rows) {
        names.append(QFileInfo(m_results.at(row).path).fileName());
    }
    QApplication::clipboard()->setText(names.join(QLatin1Char('\n')));
    statusBar()->showMessage(QStringLiteral("已复制 %1 个文件名").arg(names.size()), 2000);
}

QStringList MainWindow::filterTokens() const
{
    QStringList tokens;
    if (m_typeFilter) {
        switch (m_typeFilter->currentIndex()) {
        case 1:
            tokens << QStringLiteral("type:file");
            break;
        case 2:
            tokens << QStringLiteral("type:dir");
            break;
        default:
            break;
        }
    }
    if (m_extFilter) {
        QStringList extensions;
        const QStringList parts = m_extFilter->text().split(QRegExp(QStringLiteral("[,;\\s]+")), QString::SkipEmptyParts);
        for (QString part : parts) {
            part = part.trimmed();
            while (part.startsWith(QLatin1Char('.'))) {
                part.remove(0, 1);
            }
            if (!part.isEmpty()) {
                extensions << part.toLower();
            }
        }
        if (!extensions.isEmpty()) {
            tokens << QStringLiteral("ext:") + extensions.join(QLatin1Char(','));
        }
    }
    if (m_sizeFilter) {
        switch (m_sizeFilter->currentIndex()) {
        case 1:
            tokens << QStringLiteral("size:>1m");
            break;
        case 2:
            tokens << QStringLiteral("size:>10m");
            break;
        case 3:
            tokens << QStringLiteral("size:>100m");
            break;
        case 4:
            tokens << QStringLiteral("size:<1m");
            break;
        default:
            break;
        }
    }
    if (m_timeFilter) {
        QDate date;
        switch (m_timeFilter->currentIndex()) {
        case 1:
            date = QDate::currentDate().addDays(-6);
            break;
        case 2:
            date = QDate::currentDate().addDays(-29);
            break;
        case 3:
            date = QDate(QDate::currentDate().year(), 1, 1);
            break;
        default:
            break;
        }
        if (date.isValid()) {
            tokens << QStringLiteral("dm:>=") + date.toString(QStringLiteral("yyyy-MM-dd"));
        }
    }
    return tokens;
}

QString MainWindow::effectiveQuery() const
{
    QString query = m_search ? m_search->text().trimmed() : QString();
    const QStringList tokens = filterTokens();
    for (const QString &token : tokens) {
        if (!query.isEmpty()) {
            query += QLatin1Char(' ');
        }
        query += token;
    }
    return query;
}

void MainWindow::onFiltersChanged()
{
    m_requestedLimit = kInitialResults;
    if (effectiveQuery().isEmpty()) {
        m_debounce->stop();
        requestQuery();
    } else {
        m_debounce->start();
    }
}

void MainWindow::clearFilters()
{
    resetFilterControls();
    m_requestedLimit = kInitialResults;
    m_debounce->stop();
    requestQuery();
}

void MainWindow::resetFilterControls()
{
    if (!m_typeFilter) {
        return;
    }
    const QSignalBlocker b1(m_typeFilter);
    const QSignalBlocker b2(m_sizeFilter);
    const QSignalBlocker b3(m_timeFilter);
    const QSignalBlocker b4(m_extFilter);
    m_typeFilter->setCurrentIndex(0);
    m_sizeFilter->setCurrentIndex(0);
    m_timeFilter->setCurrentIndex(0);
    m_extFilter->clear();
}

void MainWindow::refreshHistoryList()
{
    if (!m_historyList) {
        return;
    }
    m_historyList->clear();
    const QStringList items = loadHistory();
    for (const QString &item : items) {
        m_historyList->addItem(item);
    }
}

void MainWindow::addHistoryEntry(const QString &query)
{
    const QString trimmed = query.trimmed();
    if (trimmed.isEmpty()) {
        return;
    }
    QStringList items = loadHistory();
    if (!items.isEmpty() && items.first() == trimmed) {
        return;
    }
    items.removeAll(trimmed);
    items.prepend(trimmed);
    while (items.size() > 50) {
        items.removeLast();
    }
    if (saveHistory(items)) {
        refreshHistoryList();
    }
}

void MainWindow::onHistoryClicked(QListWidgetItem *item)
{
    if (item) {
        setQueryAndRun(item->text());
    }
}

void MainWindow::clearHistory()
{
    if (m_historyTimer) {
        m_historyTimer->stop();
    }
    if (saveHistory(QStringList())) {
        refreshHistoryList();
        statusBar()->showMessage(QStringLiteral("已清空搜索历史"), 2000);
    }
}

void MainWindow::updatePreview()
{
    if (!m_preview) {
        return;
    }
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        m_preview->clear();
        return;
    }
    if (rows.size() > 1) {
        m_preview->setPlainText(QStringLiteral("已选择 %1 项。\n\n右键可批量复制路径/文件名、移到回收站、永久删除。").arg(rows.size()));
        return;
    }
    const int row = rows.first();
    const SearchResult &result = m_results.at(row);
    const QFileInfo info(result.path);
    QString meta;
    meta += QStringLiteral("<b>名称：</b>%1<br>").arg(info.fileName().toHtmlEscaped());
    meta += QStringLiteral("<b>路径：</b>%1<br>").arg(result.path.toHtmlEscaped());
    meta += QStringLiteral("<b>类型：</b>%1<br>").arg(result.isDir ? QStringLiteral("目录") : QStringLiteral("文件"));
    meta += QStringLiteral("<b>大小：</b>%1<br>").arg(result.isDir ? QStringLiteral("-") : humanSize(result.size));
    meta += QStringLiteral("<b>修改时间：</b>%1<br>").arg(result.isDir ? QStringLiteral("-") : formatTime(result.mtimeNs));
    meta += QStringLiteral("<b>来源：</b>%1<br>").arg(sourceLabel(result));
    if (!result.isDir) {
        QString content;
        QString error;
        if (m_client->preview(result.path, effectiveQuery(), &content, &error)) {
            if (!content.isEmpty()) {
                QString snippetHtml = content.toHtmlEscaped();
                snippetHtml.replace(QChar(1),
                                    QStringLiteral("<span style=\"background-color:#ffe58f; color:#000;\">"));
                snippetHtml.replace(QChar(2), QStringLiteral("</span>"));
                meta += QStringLiteral("<br><b>内容摘要</b>（高亮为内容匹配项）：<br>");
                meta += snippetHtml.left(20000);
            } else {
                meta += QStringLiteral("<br><b>内容摘要：</b>（空）");
            }
        } else {
            meta += QStringLiteral("<br><b>内容摘要：</b>未建立内容索引（仅文件名结果或该类型不支持）");
        }
    }
    m_preview->setHtml(QStringLiteral("<div style=\"line-height:140%;\">%1</div>").arg(meta));
}

void MainWindow::showProperties()
{
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        return;
    }
    if (rows.size() > 1) {
        QString text = QStringLiteral("已选择 %1 项：\n\n").arg(rows.size());
        int shown = 0;
        qint64 totalSize = 0;
        for (int row : rows) {
            const SearchResult &result = m_results.at(row);
            if (!result.isDir) {
                totalSize += result.size;
            }
            if (shown < 20) {
                text += QStringLiteral("• %1\n").arg(result.path);
                ++shown;
            }
        }
        if (rows.size() > shown) {
            text += QStringLiteral("… 以及另外 %1 项\n").arg(rows.size() - shown);
        }
        text += QStringLiteral("\n非目录文件索引大小合计：%1（%2 字节）").arg(humanSize(totalSize)).arg(totalSize);
        QMessageBox::information(this, QStringLiteral("属性"), text);
        return;
    }
    const SearchResult &result = m_results.at(rows.first());
    const QFileInfo info(result.path);
    QString text;
    text += QStringLiteral("名称：%1\n").arg(info.fileName());
    text += QStringLiteral("路径：%1\n").arg(result.path);
    text += QStringLiteral("类型：%1\n").arg(result.isDir || info.isDir() ? QStringLiteral("目录") : QStringLiteral("文件"));
    text += QStringLiteral("索引大小：%1 字节\n").arg(result.isDir ? 0 : result.size);
    if (!result.isDir) {
        text += QStringLiteral("实际大小：%1 字节\n").arg(info.exists() ? info.size() : 0);
    }
    if (result.mtimeNs > 0) {
        text += QStringLiteral("修改时间：%1\n").arg(formatTime(result.mtimeNs));
    }
    text += QStringLiteral("来源：%1\n").arg(sourceLabel(result));
    text += QStringLiteral("存在：%1\n").arg(info.exists() ? QStringLiteral("是") : QStringLiteral("否"));
    text += QStringLiteral("可读：%1  可写：%2\n")
                .arg(info.isReadable() ? QStringLiteral("是") : QStringLiteral("否"))
                .arg(info.isWritable() ? QStringLiteral("是") : QStringLiteral("否"));
    QMessageBox::information(this, QStringLiteral("属性"), text);
}

void MainWindow::refreshAfterMutation()
{
    m_debounce->stop();
    requestQuery();
}

void MainWindow::moveSelectedToTrash()
{
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        return;
    }
    if (rows.size() > 1) {
        const QMessageBox::StandardButton answer = QMessageBox::question(
            this,
            QStringLiteral("移到回收站"),
            QStringLiteral("确定将选中的 %1 项移到回收站吗？").arg(rows.size()),
            QMessageBox::Yes | QMessageBox::No,
            QMessageBox::Yes);
        if (answer != QMessageBox::Yes) {
            return;
        }
    }
    QStringList failures;
    int moved = 0;
    for (int row : rows) {
        const QString path = m_results.at(row).path;
        QString error;
        if (movePathToTrash(path, &error)) {
            ++moved;
        } else {
            failures.append(QStringLiteral("%1：%2").arg(path, error));
        }
    }
    if (!failures.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("移到回收站"),
                             QStringLiteral("部分项目移到回收站失败：\n%1").arg(failures.join(QLatin1Char('\n'))));
    }
    if (moved > 0) {
        statusBar()->showMessage(QStringLiteral("已将 %1 项移到回收站").arg(moved), 3000);
        refreshAfterMutation();
    }
}

void MainWindow::deleteSelectedPermanently()
{
    const QVector<int> rows = selectedRows();
    if (rows.isEmpty()) {
        return;
    }
    QStringList preview;
    for (int i = 0; i < rows.size() && i < 6; ++i) {
        preview.append(m_results.at(rows.at(i)).path);
    }
    if (rows.size() > preview.size()) {
        preview.append(QStringLiteral("… 以及另外 %1 项").arg(rows.size() - preview.size()));
    }
    const QMessageBox::StandardButton answer = QMessageBox::warning(
        this,
        QStringLiteral("永久删除"),
        QStringLiteral("确定永久删除选中的 %1 项吗？此操作不可恢复（目录会连同其中内容一起删除）：\n%2")
            .arg(rows.size())
            .arg(preview.join(QLatin1Char('\n'))),
        QMessageBox::Yes | QMessageBox::No,
        QMessageBox::No);
    if (answer != QMessageBox::Yes) {
        return;
    }
    QStringList failures;
    int deleted = 0;
    for (int row : rows) {
        const QString path = m_results.at(row).path;
        const QFileInfo info(path);
        bool ok = false;
        if (info.isDir()) {
            ok = QDir(path).removeRecursively();
        } else {
            ok = QFile::remove(path);
        }
        if (ok) {
            ++deleted;
        } else {
            failures.append(path);
        }
    }
    if (!failures.isEmpty()) {
        QMessageBox::warning(this, QStringLiteral("永久删除"),
                             QStringLiteral("部分项目删除失败（权限不足或文件已不存在）：\n%1")
                                 .arg(failures.join(QLatin1Char('\n'))));
    }
    if (deleted > 0) {
        statusBar()->showMessage(QStringLiteral("已永久删除 %1 项").arg(deleted), 3000);
        refreshAfterMutation();
    }
}

void MainWindow::manageSavedSearches()
{
    QDialog dialog(this);
    dialog.setWindowTitle(QStringLiteral("管理保存的搜索"));
    dialog.resize(560, 380);
    auto *layout = new QVBoxLayout(&dialog);
    auto *hint = new QLabel(QStringLiteral("双击或点击“执行”运行；可编辑查询、重命名或删除。"), &dialog);
    layout->addWidget(hint);
    auto *list = new QListWidget(&dialog);
    layout->addWidget(list, 1);
    auto *buttons = new QHBoxLayout();
    auto *runButton = new QPushButton(QStringLiteral("执行"), &dialog);
    auto *editButton = new QPushButton(QStringLiteral("编辑查询…"), &dialog);
    auto *renameButton = new QPushButton(QStringLiteral("重命名…"), &dialog);
    auto *deleteButton = new QPushButton(QStringLiteral("删除"), &dialog);
    auto *closeButton = new QPushButton(QStringLiteral("关闭"), &dialog);
    buttons->addWidget(runButton);
    buttons->addWidget(editButton);
    buttons->addWidget(renameButton);
    buttons->addWidget(deleteButton);
    buttons->addStretch(1);
    buttons->addWidget(closeButton);
    layout->addLayout(buttons);

    QVector<SavedEntry> items = loadSavedSearches();
    auto reload = [&]() {
        const int keepRow = list->currentRow();
        list->clear();
        for (const SavedEntry &entry : items) {
            auto *item = new QListWidgetItem(entry.name, list);
            item->setToolTip(entry.query);
        }
        if (keepRow >= 0 && keepRow < list->count()) {
            list->setCurrentRow(keepRow);
        }
    };
    auto persist = [&]() {
        if (!saveSavedSearches(items)) {
            QMessageBox::warning(&dialog, QStringLiteral("保存搜索"),
                                 QStringLiteral("无法写入 %1").arg(savedSearchesPath()));
            return false;
        }
        populateSavedMenu();
        return true;
    };
    auto runCurrent = [&]() {
        const int row = list->currentRow();
        if (row < 0 || row >= items.size()) {
            return;
        }
        const QString query = items.at(row).query;
        dialog.accept();
        setQueryAndRun(query);
    };
    connect(list, &QListWidget::itemDoubleClicked, &dialog, [&](QListWidgetItem *) { runCurrent(); });
    connect(runButton, &QPushButton::clicked, &dialog, runCurrent);
    connect(editButton, &QPushButton::clicked, &dialog, [&]() {
        const int row = list->currentRow();
        if (row < 0 || row >= items.size()) {
            return;
        }
        bool ok = false;
        const QString query = QInputDialog::getText(&dialog, QStringLiteral("编辑查询"),
                                                    QStringLiteral("查询表达式："), QLineEdit::Normal,
                                                    items.at(row).query, &ok).trimmed();
        if (!ok || query.isEmpty()) {
            return;
        }
        items[row].query = query;
        if (persist()) {
            reload();
        }
    });
    connect(renameButton, &QPushButton::clicked, &dialog, [&]() {
        const int row = list->currentRow();
        if (row < 0 || row >= items.size()) {
            return;
        }
        bool ok = false;
        QString name = QInputDialog::getText(&dialog, QStringLiteral("重命名"),
                                             QStringLiteral("名称："), QLineEdit::Normal,
                                             items.at(row).name, &ok).trimmed();
        if (!ok || name.isEmpty()) {
            return;
        }
        if (name.size() > 128 || name.contains(QRegExp(QStringLiteral("[\\x00-\\x1f]")))) {
            QMessageBox::warning(&dialog, QStringLiteral("重命名"), QStringLiteral("名称不合法"));
            return;
        }
        for (int i = 0; i < items.size(); ++i) {
            if (i != row && items.at(i).name == name) {
                QMessageBox::warning(&dialog, QStringLiteral("重命名"),
                                     QStringLiteral("已存在同名保存的搜索：%1").arg(name));
                return;
            }
        }
        items[row].name = name;
        if (persist()) {
            reload();
        }
    });
    connect(deleteButton, &QPushButton::clicked, &dialog, [&]() {
        const int row = list->currentRow();
        if (row < 0 || row >= items.size()) {
            return;
        }
        const QMessageBox::StandardButton answer = QMessageBox::question(
            &dialog, QStringLiteral("删除保存的搜索"),
            QStringLiteral("确定删除“%1”吗？").arg(items.at(row).name),
            QMessageBox::Yes | QMessageBox::No, QMessageBox::No);
        if (answer != QMessageBox::Yes) {
            return;
        }
        items.removeAt(row);
        if (persist()) {
            reload();
        }
    });
    connect(closeButton, &QPushButton::clicked, &dialog, &QDialog::accept);
    reload();
    dialog.exec();
}

void MainWindow::showDiagnostics()
{
    QStringList lines;
    QString error;
    if (!m_client->status(&lines, &error)) {
        QMessageBox::warning(this, QStringLiteral("诊断状态"),
                             QStringLiteral("无法读取守护进程状态：%1").arg(error));
        return;
    }
    QMap<QString, QString> values;
    for (const QString &line : lines) {
        if (line.startsWith(QStringLiteral("root["))
            || line.startsWith(QStringLiteral("list["))
            || line.startsWith(QStringLiteral("content_dir["))
            || line.startsWith(QStringLiteral("content_error["))
            || line.startsWith(QStringLiteral("content_skip["))) {
            continue;
        }
        const int separator = line.indexOf(QLatin1Char('='));
        if (separator > 0) {
            values.insert(line.left(separator), line.mid(separator + 1));
        }
    }
    const auto num = [&](const QString &key) -> qint64 {
        return values.value(key).toLongLong();
    };
    const auto text = [&](const QString &key, const QString &fallback = QStringLiteral("-")) -> QString {
        const QString value = values.value(key);
        return value.isEmpty() ? fallback : value;
    };
    QStringList report;
    report << QStringLiteral("守护进程：可达");
    report << QStringLiteral("版本：%1（protocol %2）").arg(text(QStringLiteral("daemon_version")), text(QStringLiteral("protocol")));
    report << QStringLiteral("文件名索引：根目录 %1 个，基础文件 %2，段 %3，索引 %4 字节")
                  .arg(num(QStringLiteral("roots")))
                  .arg(num(QStringLiteral("base_files")))
                  .arg(num(QStringLiteral("base_segments")))
                  .arg(num(QStringLiteral("base_bytes")));
    report << QStringLiteral("快照 generation=%1，重建中=%2，暂停=%3，重建次数=%4，重建失败=%5")
                  .arg(num(QStringLiteral("generation")))
                  .arg(text(QStringLiteral("rebuilding"), QStringLiteral("false")))
                  .arg(text(QStringLiteral("paused"), QStringLiteral("false")))
                  .arg(num(QStringLiteral("reindex_count")))
                  .arg(num(QStringLiteral("reindex_failures")));
    report << QStringLiteral("查询次数：%1，运行时间：%2 秒")
                  .arg(num(QStringLiteral("queries")))
                  .arg(num(QStringLiteral("uptime_secs")));
    if (text(QStringLiteral("content_enabled"), QStringLiteral("false")) == QStringLiteral("true")) {
        report << QStringLiteral("内容搜索：开启，目录 %1 个，已索引 %2，解析失败 %3，跳过 %4，配额 %5/%6 字节，扫描中=%7")
                      .arg(num(QStringLiteral("content_dir_count")))
                      .arg(num(QStringLiteral("content_indexed")))
                      .arg(num(QStringLiteral("content_errors")))
                      .arg(num(QStringLiteral("content_skipped")))
                      .arg(num(QStringLiteral("content_used_bytes")))
                      .arg(num(QStringLiteral("content_quota_bytes")))
                      .arg(text(QStringLiteral("content_scanning"), QStringLiteral("false")));
    } else {
        report << QStringLiteral("内容搜索：关闭");
    }
    QStringList warnings;
    if (text(QStringLiteral("paused")) == QStringLiteral("true")) {
        warnings << QStringLiteral("索引处于暂停状态");
    }
    if (text(QStringLiteral("rebuilding")) == QStringLiteral("true")) {
        warnings << QStringLiteral("索引正在重建");
    }
    if (num(QStringLiteral("reindex_failures")) > 0) {
        warnings << QStringLiteral("有 %1 次重建失败").arg(num(QStringLiteral("reindex_failures")));
    }
    if (num(QStringLiteral("content_errors")) > 0) {
        warnings << QStringLiteral("有 %1 个文件内容解析失败（可在“内容搜索覆盖范围…”查看原因）")
                        .arg(num(QStringLiteral("content_errors")));
    }
    if (num(QStringLiteral("content_skipped")) > 0) {
        warnings << QStringLiteral("有 %1 个文件因大小或配额被跳过（可在“内容搜索覆盖范围…”查看原因）")
                        .arg(num(QStringLiteral("content_skipped")));
    }
    if (warnings.isEmpty()) {
        report << QStringLiteral("警告：无");
    } else {
        report << QStringLiteral("警告：");
        for (const QString &warning : warnings) {
            report << QStringLiteral("  - %1").arg(warning);
        }
    }
    QMessageBox::information(this, QStringLiteral("诊断状态"), report.join(QLatin1Char('\n')));
}

void MainWindow::resetContentIndex()
{
    const QMessageBox::StandardButton answer = QMessageBox::question(
        this,
        QStringLiteral("重置内容索引"),
        QStringLiteral("将清空内容索引并重新扫描配置的内容目录（文件名索引不受影响）。\n\n确定继续吗？"),
        QMessageBox::Yes | QMessageBox::No,
        QMessageBox::No);
    if (answer != QMessageBox::Yes) {
        return;
    }
    QString error;
    if (!m_client->contentReset(&error)) {
        QMessageBox::warning(this, QStringLiteral("重置内容索引"), error);
        return;
    }
    statusBar()->showMessage(QStringLiteral("内容索引已重置，正在重新扫描…"), 5000);
    if (!effectiveQuery().isEmpty()) {
        requestQuery();
    }
}

void MainWindow::openConfigDirectory()
{
    const QString directory = QFileInfo(configFilePath()).absolutePath();
    if (!QDir().mkpath(directory)) {
        QMessageBox::warning(this, QStringLiteral("打开配置目录"),
                             QStringLiteral("无法创建目录：%1").arg(directory));
        return;
    }
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(directory))) {
        QMessageBox::information(this, QStringLiteral("打开配置目录"),
                                 QStringLiteral("无法打开文件管理器，配置目录为：\n%1").arg(directory));
    }
}

void MainWindow::openDataDirectory()
{
    const QString directory = configuredDataDir(configFilePath());
    if (!QDir().mkpath(directory)) {
        QMessageBox::warning(this, QStringLiteral("打开数据目录"),
                             QStringLiteral("无法创建目录：%1").arg(directory));
        return;
    }
    if (!QDesktopServices::openUrl(QUrl::fromLocalFile(directory))) {
        QMessageBox::information(this, QStringLiteral("打开数据目录"),
                                 QStringLiteral("无法打开文件管理器，数据目录为：\n%1").arg(directory));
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

void MainWindow::showHelp()
{
    auto *dialog = new QDialog(this);
    dialog->setAttribute(Qt::WA_DeleteOnClose);
    dialog->setWindowTitle(QStringLiteral("麒麟文件搜索 使用手册"));
    dialog->resize(920, 720);

    auto *layout = new QVBoxLayout(dialog);
    auto *browser = new QTextBrowser(dialog);
    browser->setOpenExternalLinks(true);
    browser->setSource(QUrl(QStringLiteral("qrc:/manual.html")));
    if (browser->document()->isEmpty()) {
        QFile manual(QStringLiteral(":/manual.html"));
        if (manual.open(QIODevice::ReadOnly | QIODevice::Text)) {
            browser->setHtml(QString::fromUtf8(manual.readAll()));
        } else {
            browser->setPlainText(QStringLiteral("使用手册资源缺失，请从程序包的 docs/user-manual.html 查看。"));
        }
    }
    layout->addWidget(browser, 1);

    auto *buttons = new QHBoxLayout();
    buttons->addStretch(1);
    auto *closeButton = new QPushButton(QStringLiteral("关闭"), dialog);
    connect(closeButton, &QPushButton::clicked, dialog, &QDialog::accept);
    buttons->addWidget(closeButton);
    layout->addLayout(buttons);

    dialog->show();
}

void MainWindow::quitApplication()
{
    m_allowQuit = true;
    qApp->quit();
}
