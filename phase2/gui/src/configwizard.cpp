#include "configwizard.h"

#include <QCheckBox>
#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QFileDialog>
#include <QFileInfo>
#include <QFormLayout>
#include <QGroupBox>
#include <QHBoxLayout>
#include <QLabel>
#include <QListWidget>
#include <QMessageBox>
#include <QProcess>
#include <QPushButton>
#include <QRegExp>
#include <QSaveFile>
#include <QSpinBox>
#include <QStandardPaths>
#include <QTextStream>
#include <QVBoxLayout>
#include <QWizardPage>

namespace {
struct ContentTypeInfo {
    const char *ext;
    const char *label;
};

const ContentTypeInfo kContentTypes[] = {
    {"txt", "txt — 纯文本"},
    {"md", "md — Markdown"},
    {"markdown", "markdown — Markdown"},
    {"log", "log — 日志文本"},
    {"csv", "csv — CSV 文本"},
    {"json", "json — JSON 文本"},
    {"xml", "xml — XML 文本"},
    {"html", "html — 网页"},
    {"htm", "htm — 网页"},
    {"docx", "docx — Word 文档"},
    {"xlsx", "xlsx — Excel 表格"},
    {"pptx", "pptx — PowerPoint 演示"},
    {"odt", "odt — ODF 文档"},
    {"ods", "ods — ODF 表格"},
    {"odp", "odp — ODF 演示"},
    {"pdf", "pdf — PDF 文档"},
};

const qint64 kMiB = 1024LL * 1024LL;

QString unquoteValue(const QString &value)
{
    const QString trimmed = value.trimmed();
    if (trimmed.size() >= 2) {
        const QChar first = trimmed.at(0);
        const QChar last = trimmed.at(trimmed.size() - 1);
        if ((first == QLatin1Char('"') && last == QLatin1Char('"'))
            || (first == QLatin1Char('\'') && last == QLatin1Char('\''))) {
            return trimmed.mid(1, trimmed.size() - 2);
        }
    }
    return trimmed;
}

bool parseBool(const QString &value, bool fallback)
{
    const QString lower = value.trimmed().toLower();
    if (lower == QStringLiteral("true") || lower == QStringLiteral("1")
        || lower == QStringLiteral("yes") || lower == QStringLiteral("on")) {
        return true;
    }
    if (lower == QStringLiteral("false") || lower == QStringLiteral("0")
        || lower == QStringLiteral("no") || lower == QStringLiteral("off")) {
        return false;
    }
    return fallback;
}

int bytesToMb(qint64 bytes, int minimum, int maximum)
{
    if (bytes <= 0) {
        return minimum == 0 ? 0 : maximum;
    }
    const double mib = static_cast<double>(bytes) / static_cast<double>(kMiB);
    int value = minimum == 0 ? qRound(mib) : qMax(1, qRound(mib));
    if (value < minimum) value = minimum;
    if (value > maximum) value = maximum;
    return value;
}

QStringList splitList(const QString &value)
{
    QString cleaned = value;
    cleaned.replace(QLatin1Char(','), QLatin1Char(' '));
    return cleaned.split(QRegExp(QStringLiteral("\\s+")), QString::SkipEmptyParts);
}

void addUniqueItem(QListWidget *list, const QString &value)
{
    const QString cleaned = QDir::cleanPath(value.trimmed());
    if (cleaned.isEmpty()) {
        return;
    }
    for (int i = 0; i < list->count(); ++i) {
        if (list->item(i)->text() == cleaned) {
            return;
        }
    }
    list->addItem(cleaned);
}

QStringList defaultRootSuggestions()
{
    QStringList suggestions;
    const QString home = QDir::homePath();
    const QStringList names = {QStringLiteral("文档"), QStringLiteral("桌面"),
                               QStringLiteral("下载"), QStringLiteral("Downloads"),
                               QStringLiteral("Documents")};
    for (const QString &name : names) {
        const QString path = home + QLatin1Char('/') + name;
        if (QFileInfo(path).isDir()) {
            suggestions.append(QDir::cleanPath(path));
            if (suggestions.size() >= 3) {
                break;
            }
        }
    }
    if (suggestions.isEmpty()) {
        suggestions.append(QDir::cleanPath(home));
    }
    return suggestions;
}

QString desktopExecEscape(QString path)
{
    path.replace(QLatin1Char('\\'), QStringLiteral("\\\\"));
    path.replace(QLatin1Char('"'), QStringLiteral("\\\""));
    path.replace(QLatin1Char('$'), QStringLiteral("\\$"));
    path.replace(QLatin1Char('`'), QStringLiteral("\\`"));
    return path;
}

bool installAppMenuEntry(QString *error)
{
    const QString appDir = QCoreApplication::applicationDirPath();
    const QString script = appDir + QStringLiteral("/scripts/install_app_entry.sh");
    if (!QFileInfo(script).isFile()) {
        if (error) {
            *error = QStringLiteral("找不到安装脚本：%1").arg(script);
        }
        return false;
    }
    QProcess process;
    process.start(QStringLiteral("bash"), QStringList() << script << QStringLiteral("--app-dir") << appDir);
    if (!process.waitForStarted(5000)) {
        if (error) *error = QStringLiteral("无法启动应用菜单安装脚本");
        return false;
    }
    if (!process.waitForFinished(15000)) {
        process.kill();
        if (error) *error = QStringLiteral("应用菜单安装脚本执行超时");
        return false;
    }
    if (process.exitStatus() != QProcess::NormalExit || process.exitCode() != 0) {
        if (error) {
            *error = QString::fromLocal8Bit(process.readAllStandardError()).trimmed();
            if (error->isEmpty()) {
                *error = QStringLiteral("应用菜单安装脚本返回错误");
            }
        }
        return false;
    }
    return true;
}

QString guiAutostartPath()
{
    return QStandardPaths::writableLocation(QStandardPaths::ConfigLocation)
        + QStringLiteral("/autostart/ksearchgui.desktop");
}

bool setGuiAutostart(bool enabled, QString *error)
{
    const QString path = guiAutostartPath();
    if (!enabled) {
        if (QFileInfo::exists(path) && !QFileInfo(path).isDir() && !QFile::remove(path)) {
            if (error) *error = QStringLiteral("无法删除 %1").arg(path);
            return false;
        }
        return true;
    }
    const QFileInfo targetInfo(path);
    const QString parentPath = targetInfo.absolutePath();
    const QFileInfo parentInfo(parentPath);
    if (parentInfo.exists() && !parentInfo.isDir()) {
        if (error) {
            *error = QStringLiteral("路径 %1 已存在但不是目录").arg(parentPath);
        }
        return false;
    }
    if (!QDir().mkpath(parentPath)) {
        if (error) *error = QStringLiteral("无法创建自启动目录：%1").arg(parentPath);
        return false;
    }
    if (!QFileInfo(parentPath).isWritable()) {
        // 如果是当前用户拥有的目录但缺少写权限，尝试补上属主写/执行权限。
        QFile::setPermissions(parentPath,
                              QFileInfo(parentPath).permissions()
                                  | QFileDevice::ReadOwner | QFileDevice::WriteOwner
                                  | QFileDevice::ExeOwner);
    }
    if (targetInfo.exists() && targetInfo.isDir()) {
        if (error) {
            *error = QStringLiteral("目标路径已存在且是目录：%1").arg(path);
        }
        return false;
    }

    const QString executable = desktopExecEscape(QCoreApplication::applicationFilePath());
    const QString content =
        QStringLiteral("[Desktop Entry]\n"
                       "Type=Application\n"
                       "Name=Kylin Search\n"
                       "Comment=Kylin file search\n"
                       "Exec=\"%1\" --hidden\n"
                       "Terminal=false\n"
                       "X-GNOME-Autostart-enabled=true\n")
            .arg(executable);

    QSaveFile file(path);
    if (!file.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        const QString firstError = file.errorString();
        // 少数环境下已存在文件/权限状态会让 QSaveFile 无法准备临时文件；尝试清理旧文件后重试。
        if (targetInfo.exists() && targetInfo.isFile()) {
            QFile::remove(path);
        }
        QSaveFile retry(path);
        if (retry.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
            const QByteArray bytes = content.toUtf8();
            if (retry.write(bytes) == bytes.size() && retry.commit()) {
                return true;
            }
        }
        QFile direct(path);
        if (direct.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
            const QByteArray bytes = content.toUtf8();
            if (direct.write(bytes) == bytes.size()) {
                direct.flush();
                direct.close();
                return true;
            }
        }
        if (error) {
            *error = QStringLiteral("无法写入 %1（%2；目录可写=%3）")
                         .arg(path,
                              direct.errorString().isEmpty() ? firstError : direct.errorString(),
                              QFileInfo(parentPath).isWritable() ? QStringLiteral("是")
                                                                 : QStringLiteral("否"));
        }
        return false;
    }
    QTextStream out(&file);
    out.setCodec("UTF-8");
    out << content;
    out.flush();
    if (!file.commit()) {
        if (error) *error = QStringLiteral("写入 %1 失败：%2").arg(path, file.errorString());
        return false;
    }
    return true;
}
}

QString defaultUserConfigPath()
{
    return QStandardPaths::writableLocation(QStandardPaths::ConfigLocation)
        + QStringLiteral("/kylin-search/config.ini");
}

QStringList allContentTypeExtensions()
{
    QStringList types;
    for (const ContentTypeInfo &info : kContentTypes) {
        types.append(QString::fromLatin1(info.ext));
    }
    return types;
}

QString expandUserPath(const QString &path)
{
    const QString trimmed = path.trimmed();
    if (trimmed == QStringLiteral("~")) {
        return QDir::homePath();
    }
    if (trimmed.startsWith(QStringLiteral("~/"))) {
        return QDir::homePath() + trimmed.mid(1);
    }
    return trimmed;
}

bool pathWithinAnyRoot(const QStringList &roots, const QString &path)
{
    const QString cleanedPath = QDir::cleanPath(expandUserPath(path));
    for (const QString &rawRoot : roots) {
        const QString root = QDir::cleanPath(expandUserPath(rawRoot));
        if (root == cleanedPath) {
            return true;
        }
        if (root == QStringLiteral("/")) {
            return true;
        }
        if (cleanedPath.startsWith(root + QLatin1Char('/'))) {
            return true;
        }
    }
    return false;
}

bool loadAppConfig(const QString &path, AppConfig *config)
{
    *config = AppConfig();
    config->existed = QFileInfo::exists(path);
    QFile file(path);
    if (!file.open(QIODevice::ReadOnly | QIODevice::Text)) {
        return false;
    }
    QTextStream in(&file);
    in.setCodec("UTF-8");
    QString section;
    bool seenAnySection = false;
    QStringList roots;
    QStringList contentDirs;
    while (!in.atEnd()) {
        const QString rawLine = in.readLine();
        const QString line = rawLine.trimmed();
        if (line.startsWith(QLatin1Char('[')) && line.endsWith(QLatin1Char(']'))) {
            seenAnySection = true;
            section = line.mid(1, line.size() - 2).trimmed().toLower();
            continue;
        }
        if (!seenAnySection) {
            config->prefixLines.append(rawLine);
            continue;
        }
        if (section == QStringLiteral("general")) {
            config->generalLines.append(rawLine);
            continue;
        }
        if (line.isEmpty() || line.startsWith(QLatin1Char('#')) || line.startsWith(QLatin1Char(';'))) {
            continue;
        }
        const int equals = line.indexOf(QLatin1Char('='));
        if (equals <= 0) {
            continue;
        }
        const QString key = line.left(equals).trimmed().toLower();
        const QString value = unquoteValue(line.mid(equals + 1));
        if (section == QStringLiteral("root")) {
            if (key == QStringLiteral("path") && !value.isEmpty()) {
                const QString cleaned = QDir::cleanPath(value);
                if (!roots.contains(cleaned)) {
                    roots.append(cleaned);
                }
            }
        } else if (section == QStringLiteral("content")) {
            if (key == QStringLiteral("enabled") || key == QStringLiteral("enable")) {
                config->contentEnabled = parseBool(value, config->contentEnabled);
            } else if (key == QStringLiteral("dir") || key == QStringLiteral("path")) {
                if (!value.isEmpty()) {
                    const QString cleaned = QDir::cleanPath(value);
                    if (!contentDirs.contains(cleaned)) {
                        contentDirs.append(cleaned);
                    }
                }
            } else if (key == QStringLiteral("types") || key == QStringLiteral("type")) {
                config->types.append(splitList(value));
            } else if (key == QStringLiteral("max_file_size")) {
                bool ok = false;
                const qint64 parsed = value.toLongLong(&ok);
                if (ok && parsed > 0) {
                    config->maxFileSizeBytes = parsed;
                }
            } else if (key == QStringLiteral("max_index_bytes")) {
                bool ok = false;
                const qint64 parsed = value.toLongLong(&ok);
                if (ok && parsed >= 0) {
                    config->maxIndexBytes = parsed;
                }
            } else if (key == QStringLiteral("parse_timeout_secs")) {
                bool ok = false;
                const int parsed = value.toInt(&ok);
                if (ok && parsed > 0) {
                    config->parseTimeoutSecs = parsed;
                }
            } else if (key == QStringLiteral("scan_interval_secs")) {
                bool ok = false;
                const int parsed = value.toInt(&ok);
                if (ok && parsed >= 0) {
                    config->scanIntervalSecs = parsed;
                }
            } else if (key == QStringLiteral("worker_memory_mb")) {
                bool ok = false;
                const int parsed = value.toInt(&ok);
                if (ok && parsed >= 32) {
                    config->workerMemoryMb = parsed;
                }
            } else if (key == QStringLiteral("workers")) {
                bool ok = false;
                const int parsed = value.toInt(&ok);
                if (ok && parsed >= 1 && parsed <= 16) {
                    config->workers = parsed;
                }
            } else if (key == QStringLiteral("worker_nice")) {
                bool ok = false;
                const int parsed = value.toInt(&ok);
                if (ok && parsed >= 0 && parsed <= 19) {
                    config->workerNice = parsed;
                }
            } else if (key == QStringLiteral("throttle_ms")) {
                bool ok = false;
                const int parsed = value.toInt(&ok);
                if (ok && parsed >= 0) {
                    config->throttleMs = parsed;
                }
            }
        }
    }
    config->roots = roots;
    config->contentDirs = contentDirs;
    return true;
}

bool saveAppConfig(const QString &path, const AppConfig &config, QString *error)
{
    QStringList types = config.types;
    if (types.isEmpty()) {
        types = allContentTypeExtensions();
    }
    QString text;
    for (const QString &line : config.prefixLines) {
        text += line;
        text += QLatin1Char('\n');
    }
    text += QStringLiteral("[general]\n");
    for (const QString &line : config.generalLines) {
        text += line;
        text += QLatin1Char('\n');
    }
    text += QStringLiteral("\n[content]\n");
    text += QStringLiteral("enabled = %1\n")
                .arg(config.contentEnabled ? QStringLiteral("true") : QStringLiteral("false"));
    text += QStringLiteral("max_file_size = %1\n").arg(config.maxFileSizeBytes);
    text += QStringLiteral("max_index_bytes = %1\n").arg(config.maxIndexBytes);
    text += QStringLiteral("parse_timeout_secs = %1\n").arg(config.parseTimeoutSecs);
    text += QStringLiteral("scan_interval_secs = %1\n").arg(config.scanIntervalSecs);
    text += QStringLiteral("worker_memory_mb = %1\n").arg(config.workerMemoryMb);
    text += QStringLiteral("workers = %1\n").arg(config.workers);
    text += QStringLiteral("worker_nice = %1\n").arg(config.workerNice);
    text += QStringLiteral("throttle_ms = %1\n").arg(config.throttleMs);
    text += QStringLiteral("types = %1\n").arg(types.join(QLatin1Char(',')));
    for (const QString &dir : config.contentDirs) {
        text += QStringLiteral("dir = %1\n").arg(dir);
    }
    for (const QString &root : config.roots) {
        text += QStringLiteral("\n[root]\npath = %1\n").arg(root);
    }

    const QFileInfo targetInfo(path);
    if (!QDir().mkpath(targetInfo.absolutePath())) {
        if (error) *error = QStringLiteral("无法创建配置目录：%1").arg(targetInfo.absolutePath());
        return false;
    }
    QSaveFile file(path);
    if (!file.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
        if (error) *error = QStringLiteral("无法写入配置文件：%1").arg(path);
        return false;
    }
    QTextStream out(&file);
    out.setCodec("UTF-8");
    out << text;
    out.flush();
    if (!file.commit()) {
        if (error) *error = QStringLiteral("保存配置文件失败：%1").arg(path);
        return false;
    }
    return true;
}

// ---------------------------------------------------------------------------
// ConfigWizard（日常配置编辑）
// ---------------------------------------------------------------------------

ConfigWizard::ConfigWizard(const QString &configPath, QWidget *parent)
    : QDialog(parent)
    , m_configPath(configPath)
{
    setWindowTitle(QStringLiteral("配置向导"));
    resize(760, 680);
    setMinimumSize(680, 600);

    auto *outer = new QVBoxLayout(this);
    auto *pathLabel = new QLabel(QStringLiteral("配置文件：%1").arg(m_configPath), this);
    pathLabel->setTextInteractionFlags(Qt::TextSelectableByMouse);
    pathLabel->setWordWrap(true);
    outer->addWidget(pathLabel);

    auto *rootsBox = new QGroupBox(QStringLiteral("索引根目录（文件名搜索范围）"), this);
    auto *rootsLayout = new QHBoxLayout(rootsBox);
    m_rootsList = new QListWidget(rootsBox);
    m_rootsList->setSelectionMode(QAbstractItemView::ExtendedSelection);
    rootsLayout->addWidget(m_rootsList, 1);
    auto *rootButtons = new QVBoxLayout();
    auto *addRootButton = new QPushButton(QStringLiteral("添加目录…"), rootsBox);
    m_removeRootButton = new QPushButton(QStringLiteral("移除所选"), rootsBox);
    rootButtons->addWidget(addRootButton);
    rootButtons->addWidget(m_removeRootButton);
    rootButtons->addStretch(1);
    rootsLayout->addLayout(rootButtons);
    outer->addWidget(rootsBox);

    auto *contentBox = new QGroupBox(QStringLiteral("内容搜索（仅索引下面选中的目录和类型）"), this);
    auto *contentOuter = new QVBoxLayout(contentBox);
    m_contentEnabled = new QCheckBox(QStringLiteral("启用内容搜索（修改后需重启守护进程）"), contentBox);
    contentOuter->addWidget(m_contentEnabled);

    auto *contentColumns = new QHBoxLayout();
    auto *dirsColumn = new QVBoxLayout();
    dirsColumn->addWidget(new QLabel(QStringLiteral("内容目录（建议位于索引根目录内）"), contentBox));
    auto *dirsRow = new QHBoxLayout();
    m_contentDirsList = new QListWidget(contentBox);
    m_contentDirsList->setSelectionMode(QAbstractItemView::ExtendedSelection);
    dirsRow->addWidget(m_contentDirsList, 1);
    auto *dirButtons = new QVBoxLayout();
    auto *addContentButton = new QPushButton(QStringLiteral("添加目录…"), contentBox);
    m_removeContentDirButton = new QPushButton(QStringLiteral("移除所选"), contentBox);
    dirButtons->addWidget(addContentButton);
    dirButtons->addWidget(m_removeContentDirButton);
    dirButtons->addStretch(1);
    dirsRow->addLayout(dirButtons);
    dirsColumn->addLayout(dirsRow, 1);
    contentColumns->addLayout(dirsColumn, 2);

    auto *typesColumn = new QVBoxLayout();
    typesColumn->addWidget(new QLabel(QStringLiteral("索引类型（未勾选类型不索引）"), contentBox));
    m_typesList = new QListWidget(contentBox);
    for (const ContentTypeInfo &info : kContentTypes) {
        auto *item = new QListWidgetItem(QString::fromUtf8(info.label), m_typesList);
        item->setFlags(item->flags() | Qt::ItemIsUserCheckable);
        item->setData(Qt::UserRole, QString::fromLatin1(info.ext));
        item->setCheckState(Qt::Unchecked);
    }
    typesColumn->addWidget(m_typesList, 1);
    contentColumns->addLayout(typesColumn, 2);
    contentOuter->addLayout(contentColumns, 1);

    auto *quotaBox = new QGroupBox(QStringLiteral("配额与解析"), contentBox);
    auto *form = new QFormLayout(quotaBox);
    m_maxFileMb = new QSpinBox(quotaBox);
    m_maxFileMb->setRange(1, 10240);
    m_maxFileMb->setSuffix(QStringLiteral(" MiB"));
    m_maxFileMb->setValue(10);
    form->addRow(QStringLiteral("单文件大小上限"), m_maxFileMb);

    m_quotaMb = new QSpinBox(quotaBox);
    m_quotaMb->setRange(0, 1048576);
    m_quotaMb->setSpecialValueText(QStringLiteral("不限"));
    m_quotaMb->setSuffix(QStringLiteral(" MiB"));
    m_quotaMb->setValue(256);
    form->addRow(QStringLiteral("内容索引配额"), m_quotaMb);

    m_timeoutSecs = new QSpinBox(quotaBox);
    m_timeoutSecs->setRange(1, 600);
    m_timeoutSecs->setSuffix(QStringLiteral(" 秒"));
    m_timeoutSecs->setValue(10);
    form->addRow(QStringLiteral("单文件解析超时"), m_timeoutSecs);

    m_scanIntervalSecs = new QSpinBox(quotaBox);
    m_scanIntervalSecs->setRange(0, 86400);
    m_scanIntervalSecs->setSpecialValueText(QStringLiteral("仅启动/手动重扫"));
    m_scanIntervalSecs->setSuffix(QStringLiteral(" 秒"));
    m_scanIntervalSecs->setValue(60);
    form->addRow(QStringLiteral("周期重扫间隔"), m_scanIntervalSecs);

    m_workerMemoryMb = new QSpinBox(quotaBox);
    m_workerMemoryMb->setRange(32, 8192);
    m_workerMemoryMb->setSuffix(QStringLiteral(" MiB"));
    m_workerMemoryMb->setValue(256);
    form->addRow(QStringLiteral("解析进程内存上限"), m_workerMemoryMb);
    m_workers = new QSpinBox(quotaBox);
    m_workers->setRange(1, 16);
    m_workers->setValue(2);
    form->addRow(QStringLiteral("解析并发数"), m_workers);
    m_workerNice = new QSpinBox(quotaBox);
    m_workerNice->setRange(0, 19);
    m_workerNice->setValue(10);
    form->addRow(QStringLiteral("解析进程 nice（0-19）"), m_workerNice);
    m_throttleMs = new QSpinBox(quotaBox);
    m_throttleMs->setRange(0, 60000);
    m_throttleMs->setSuffix(QStringLiteral(" ms"));
    m_throttleMs->setValue(0);
    form->addRow(QStringLiteral("文件间限速间隔"), m_throttleMs);
    contentOuter->addWidget(quotaBox);
    outer->addWidget(contentBox, 1);

    m_hint = new QLabel(this);
    m_hint->setWordWrap(true);
    m_hint->setStyleSheet(QStringLiteral("QLabel { color: #b35c00; }"));
    outer->addWidget(m_hint);

    auto *buttonRow = new QHBoxLayout();
    buttonRow->addStretch(1);
    auto *cancelButton = new QPushButton(QStringLiteral("取消"), this);
    auto *saveButton = new QPushButton(QStringLiteral("保存"), this);
    saveButton->setDefault(true);
    buttonRow->addWidget(cancelButton);
    buttonRow->addWidget(saveButton);
    outer->addLayout(buttonRow);

    connect(addRootButton, &QPushButton::clicked, this, &ConfigWizard::addRootDir);
    connect(m_removeRootButton, &QPushButton::clicked, this, &ConfigWizard::removeRootDir);
    connect(addContentButton, &QPushButton::clicked, this, &ConfigWizard::addContentDir);
    connect(m_removeContentDirButton, &QPushButton::clicked, this, &ConfigWizard::removeContentDir);
    connect(m_rootsList, &QListWidget::itemSelectionChanged, this, &ConfigWizard::updateHint);
    connect(m_contentDirsList, &QListWidget::itemSelectionChanged, this, &ConfigWizard::updateHint);
    connect(m_contentEnabled, &QCheckBox::toggled, this, &ConfigWizard::updateHint);
    connect(m_typesList, &QListWidget::itemChanged, this, [this](QListWidgetItem *) { updateHint(); });
    connect(cancelButton, &QPushButton::clicked, this, &QDialog::reject);
    connect(saveButton, &QPushButton::clicked, this, &ConfigWizard::saveConfig);

    loadExisting();
    updateHint();
}

void ConfigWizard::loadExisting()
{
    AppConfig config;
    loadAppConfig(m_configPath, &config);
    m_loaded = config;

    for (const QString &root : config.roots) {
        addUniqueItem(m_rootsList, root);
    }
    for (const QString &dir : config.contentDirs) {
        addUniqueItem(m_contentDirsList, dir);
    }
    if (m_rootsList->count() == 0 && !config.existed) {
        const QString docs = QDir::homePath() + QStringLiteral("/文档");
        if (QFileInfo(docs).isDir()) {
            addUniqueItem(m_rootsList, docs);
        }
    }
    m_contentEnabled->setChecked(config.contentEnabled);
    m_maxFileMb->setValue(bytesToMb(config.maxFileSizeBytes, 1, 10240));
    m_quotaMb->setValue(bytesToMb(config.maxIndexBytes, 0, 1048576));
    m_timeoutSecs->setValue(qBound(1, config.parseTimeoutSecs, 600));
    m_scanIntervalSecs->setValue(qBound(0, config.scanIntervalSecs, 86400));
    m_workerMemoryMb->setValue(qBound(32, config.workerMemoryMb, 8192));
    m_workers->setValue(qBound(1, config.workers, 16));
    m_workerNice->setValue(qBound(0, config.workerNice, 19));
    m_throttleMs->setValue(qBound(0, config.throttleMs, 60000));

    const bool useAllTypes = config.types.isEmpty();
    for (int i = 0; i < m_typesList->count(); ++i) {
        QListWidgetItem *item = m_typesList->item(i);
        const QString ext = item->data(Qt::UserRole).toString();
        item->setCheckState(useAllTypes || config.types.contains(ext) ? Qt::Checked : Qt::Unchecked);
    }
}

QStringList ConfigWizard::selectedTypes() const
{
    QStringList types;
    for (int i = 0; i < m_typesList->count(); ++i) {
        const QListWidgetItem *item = m_typesList->item(i);
        if (item->checkState() == Qt::Checked) {
            types.append(item->data(Qt::UserRole).toString());
        }
    }
    return types;
}

bool ConfigWizard::isInsideAnyRoot(const QString &path) const
{
    QStringList roots;
    for (int i = 0; i < m_rootsList->count(); ++i) {
        roots.append(m_rootsList->item(i)->text());
    }
    return pathWithinAnyRoot(roots, path);
}

void ConfigWizard::addRootDir()
{
    const QString start = (m_rootsList->count() > 0)
        ? expandUserPath(m_rootsList->item(m_rootsList->count() - 1)->text())
        : QDir::homePath();
    const QString directory = QFileDialog::getExistingDirectory(this, QStringLiteral("选择索引根目录"), start);
    if (!directory.isEmpty()) {
        addUniqueItem(m_rootsList, directory);
        updateHint();
    }
}

void ConfigWizard::removeRootDir()
{
    const QList<QListWidgetItem *> selected = m_rootsList->selectedItems();
    for (QListWidgetItem *item : selected) {
        delete m_rootsList->takeItem(m_rootsList->row(item));
    }
    updateHint();
}

void ConfigWizard::addContentDir()
{
    const QString start = (m_contentDirsList->count() > 0)
        ? expandUserPath(m_contentDirsList->item(m_contentDirsList->count() - 1)->text())
        : (m_rootsList->count() > 0 ? expandUserPath(m_rootsList->item(0)->text()) : QDir::homePath());
    const QString directory = QFileDialog::getExistingDirectory(this, QStringLiteral("选择内容目录"), start);
    if (!directory.isEmpty()) {
        addUniqueItem(m_contentDirsList, directory);
        updateHint();
    }
}

void ConfigWizard::removeContentDir()
{
    const QList<QListWidgetItem *> selected = m_contentDirsList->selectedItems();
    for (QListWidgetItem *item : selected) {
        delete m_contentDirsList->takeItem(m_contentDirsList->row(item));
    }
    updateHint();
}

void ConfigWizard::updateHint()
{
    QStringList hints;
    if (m_rootsList->count() == 0) {
        hints << QStringLiteral("至少需要添加一个索引根目录。");
    }
    for (int i = 0; i < m_rootsList->count(); ++i) {
        const QString path = expandUserPath(m_rootsList->item(i)->text());
        if (!QFileInfo(path).isDir()) {
            hints << QStringLiteral("索引根目录不存在：%1").arg(m_rootsList->item(i)->text());
        }
    }
    const bool contentEnabled = m_contentEnabled->isChecked();
    if (contentEnabled && m_contentDirsList->count() == 0) {
        hints << QStringLiteral("已启用内容搜索，请至少添加一个内容目录。");
    }
    if (selectedTypes().isEmpty()) {
        hints << (contentEnabled
                      ? QStringLiteral("已启用内容搜索，请至少勾选一种索引类型。")
                      : QStringLiteral("请至少勾选一种索引类型。"));
    }
    for (int i = 0; i < m_contentDirsList->count(); ++i) {
        const QString raw = m_contentDirsList->item(i)->text();
        const QString path = expandUserPath(raw);
        if (!QFileInfo(path).isDir()) {
            hints << QStringLiteral("内容目录不存在：%1").arg(raw);
        } else if (!isInsideAnyRoot(raw)) {
            hints << QStringLiteral("内容目录不在索引根目录内：%1（只能通过 content 命令查询，不会出现在普通搜索中）").arg(raw);
        }
    }
    m_hint->setText(hints.join(QLatin1Char('\n')));
}

bool ConfigWizard::validate(QString *error, bool *contentOutsideRoots) const
{
    if (m_rootsList->count() == 0) {
        *error = QStringLiteral("至少需要添加一个索引根目录。");
        return false;
    }
    for (int i = 0; i < m_rootsList->count(); ++i) {
        const QString raw = m_rootsList->item(i)->text();
        const QString path = expandUserPath(raw);
        if (!QFileInfo(path).isDir()) {
            *error = QStringLiteral("索引根目录不存在或不是目录：%1").arg(raw);
            return false;
        }
    }
    if (selectedTypes().isEmpty()) {
        *error = QStringLiteral("请至少勾选一种索引类型。");
        return false;
    }
    if (m_contentEnabled->isChecked()) {
        if (m_contentDirsList->count() == 0) {
            *error = QStringLiteral("已启用内容搜索，请至少添加一个内容目录。");
            return false;
        }
        for (int i = 0; i < m_contentDirsList->count(); ++i) {
            const QString raw = m_contentDirsList->item(i)->text();
            const QString path = expandUserPath(raw);
            if (!QFileInfo(path).isDir()) {
                *error = QStringLiteral("内容目录不存在或不是目录：%1").arg(raw);
                return false;
            }
        }
    }
    *contentOutsideRoots = false;
    if (m_contentEnabled->isChecked()) {
        for (int i = 0; i < m_contentDirsList->count(); ++i) {
            if (!isInsideAnyRoot(m_contentDirsList->item(i)->text())) {
                *contentOutsideRoots = true;
                break;
            }
        }
    }
    return true;
}

void ConfigWizard::saveConfig()
{
    QString error;
    bool contentOutsideRoots = false;
    if (!validate(&error, &contentOutsideRoots)) {
        QMessageBox::warning(this, QStringLiteral("配置校验"), error);
        return;
    }
    if (contentOutsideRoots) {
        const QMessageBox::StandardButton answer = QMessageBox::question(
            this,
            QStringLiteral("内容目录不在索引根目录内"),
            QStringLiteral("有内容目录不在索引根目录内。\n"
                           "这些目录的内容命中只能通过 ksearchctl content / 内容接口查询，"
                           "不会出现在普通文件名搜索结果中。\n\n仍然保存吗？"),
            QMessageBox::Yes | QMessageBox::No,
            QMessageBox::No);
        if (answer != QMessageBox::Yes) {
            return;
        }
    }

    AppConfig config;
    config.prefixLines = m_loaded.prefixLines;
    config.generalLines = m_loaded.generalLines;
    for (int i = 0; i < m_rootsList->count(); ++i) {
        config.roots.append(m_rootsList->item(i)->text().trimmed());
    }
    for (int i = 0; i < m_contentDirsList->count(); ++i) {
        config.contentDirs.append(m_contentDirsList->item(i)->text().trimmed());
    }
    config.contentEnabled = m_contentEnabled->isChecked();
    config.types = selectedTypes();
    config.maxFileSizeBytes = static_cast<qint64>(m_maxFileMb->value()) * kMiB;
    config.maxIndexBytes = static_cast<qint64>(m_quotaMb->value()) * kMiB;
    config.parseTimeoutSecs = m_timeoutSecs->value();
    config.scanIntervalSecs = m_scanIntervalSecs->value();
    config.workerMemoryMb = m_workerMemoryMb->value();
    config.workers = m_workers->value();
    config.workerNice = m_workerNice->value();
    config.throttleMs = m_throttleMs->value();

    if (!saveAppConfig(m_configPath, config, &error)) {
        QMessageBox::warning(this, QStringLiteral("保存配置"), error);
        return;
    }
    m_saved = true;
    accept();
}

// ---------------------------------------------------------------------------
// SetupWizard（安装/首次配置引导）
// ---------------------------------------------------------------------------

SetupWizard::SetupWizard(const QString &configPath, QWidget *parent)
    : QWizard(parent)
    , m_configPath(configPath)
{
    setWindowTitle(QStringLiteral("麒麟文件搜索 — 安装与首次配置"));
    setWizardStyle(QWizard::ClassicStyle);
    setOption(QWizard::NoBackButtonOnStartPage, true);
    setButtonText(QWizard::NextButton, QStringLiteral("下一步"));
    setButtonText(QWizard::BackButton, QStringLiteral("上一步"));
    setButtonText(QWizard::FinishButton, QStringLiteral("完成并启动"));
    setButtonText(QWizard::CancelButton, QStringLiteral("取消"));
    resize(780, 640);

    // Page 0: 欢迎
    auto *welcomePage = new QWizardPage(this);
    welcomePage->setTitle(QStringLiteral("欢迎使用麒麟文件搜索"));
    welcomePage->setSubTitle(QStringLiteral("绿色免安装：不需要 root，只写入当前用户目录"));
    auto *welcomeLayout = new QVBoxLayout(welcomePage);
    auto *welcomeText = new QLabel(welcomePage);
    welcomeText->setWordWrap(true);
    welcomeText->setText(QStringLiteral(
        "<p>麒麟文件搜索提供文件名即时搜索和可选的内容搜索。程序不会修改系统目录，"
        "卸载只需删除用户目录下的文件。</p>"
        "<p><b>接下来几步：</b></p>"
        "<ul>"
        "<li>选择要建立索引的目录（如文档、桌面、下载）；</li>"
        "<li>可选：启用文档正文内容搜索，选择内容目录和类型；</li>"
        "<li>确认内容索引配额和解析参数；</li>"
        "<li>选择是否创建应用菜单入口和开机自动启动。</li>"
        "</ul>"
        "<p>点击“下一步”开始。</p>"));
    welcomeLayout->addWidget(welcomeText);
    welcomeLayout->addStretch(1);
    addPage(welcomePage);

    // Page 1: 索引目录
    auto *rootsPage = new QWizardPage(this);
    rootsPage->setTitle(QStringLiteral("选择索引目录"));
    rootsPage->setSubTitle(QStringLiteral("这些目录会建立文件名索引；建议选择常用文档目录，避免把大型测试/语料目录包含进来"));
    auto *rootsLayout = new QVBoxLayout(rootsPage);
    auto *rootsRow = new QHBoxLayout();
    m_rootsList = new QListWidget(rootsPage);
    m_rootsList->setSelectionMode(QAbstractItemView::ExtendedSelection);
    rootsRow->addWidget(m_rootsList, 1);
    auto *rootsButtons = new QVBoxLayout();
    auto *addRootButton = new QPushButton(QStringLiteral("添加目录…"), rootsPage);
    auto *removeRootButton = new QPushButton(QStringLiteral("移除所选"), rootsPage);
    rootsButtons->addWidget(addRootButton);
    rootsButtons->addWidget(removeRootButton);
    rootsButtons->addStretch(1);
    rootsRow->addLayout(rootsButtons);
    rootsLayout->addLayout(rootsRow, 1);
    m_rootsHint = new QLabel(rootsPage);
    m_rootsHint->setWordWrap(true);
    m_rootsHint->setStyleSheet(QStringLiteral("QLabel { color: #b35c00; }"));
    rootsLayout->addWidget(m_rootsHint);
    addPage(rootsPage);

    // Page 2: 内容搜索
    auto *contentPage = new QWizardPage(this);
    contentPage->setTitle(QStringLiteral("内容搜索（可选）"));
    contentPage->setSubTitle(QStringLiteral("只解析选中的内容目录和类型；旧版 Office（doc/xls/ppt）和 WPS 私有格式不支持"));
    auto *contentLayout = new QVBoxLayout(contentPage);
    m_contentEnabled = new QCheckBox(QStringLiteral("启用内容搜索（可以在配置向导里随时开启或关闭）"), contentPage);
    contentLayout->addWidget(m_contentEnabled);
    auto *contentColumns = new QHBoxLayout();

    auto *dirsColumn = new QVBoxLayout();
    dirsColumn->addWidget(new QLabel(QStringLiteral("内容目录（建议位于索引根目录内）"), contentPage));
    auto *dirsRow = new QHBoxLayout();
    m_contentDirsList = new QListWidget(contentPage);
    m_contentDirsList->setSelectionMode(QAbstractItemView::ExtendedSelection);
    dirsRow->addWidget(m_contentDirsList, 1);
    auto *dirButtons = new QVBoxLayout();
    auto *addContentButton = new QPushButton(QStringLiteral("添加目录…"), contentPage);
    auto *removeContentButton = new QPushButton(QStringLiteral("移除所选"), contentPage);
    dirButtons->addWidget(addContentButton);
    dirButtons->addWidget(removeContentButton);
    dirButtons->addStretch(1);
    dirsRow->addLayout(dirButtons);
    dirsColumn->addLayout(dirsRow, 1);
    contentColumns->addLayout(dirsColumn, 2);

    auto *typesColumn = new QVBoxLayout();
    typesColumn->addWidget(new QLabel(QStringLiteral("索引类型"), contentPage));
    m_typesList = new QListWidget(contentPage);
    for (const ContentTypeInfo &info : kContentTypes) {
        auto *item = new QListWidgetItem(QString::fromUtf8(info.label), m_typesList);
        item->setFlags(item->flags() | Qt::ItemIsUserCheckable);
        item->setData(Qt::UserRole, QString::fromLatin1(info.ext));
        item->setCheckState(Qt::Checked);
    }
    typesColumn->addWidget(m_typesList, 1);
    contentColumns->addLayout(typesColumn, 2);
    contentLayout->addLayout(contentColumns, 1);
    auto *unsupported = new QLabel(
        QStringLiteral("明确不索引：doc、xls、ppt、docm、xlsm、pptm、wps、et、dps；扫描件/图片不做 OCR。"),
        contentPage);
    unsupported->setWordWrap(true);
    contentLayout->addWidget(unsupported);
    m_contentHint = new QLabel(contentPage);
    m_contentHint->setWordWrap(true);
    m_contentHint->setStyleSheet(QStringLiteral("QLabel { color: #b35c00; }"));
    contentLayout->addWidget(m_contentHint);
    addPage(contentPage);

    // Page 3: 配额、选项与完成
    auto *finishPage = new QWizardPage(this);
    finishPage->setTitle(QStringLiteral("配额、选项与完成"));
    finishPage->setSubTitle(QStringLiteral("确认解析参数和附加选项，点击“完成并启动”保存配置"));
    auto *finishLayout = new QVBoxLayout(finishPage);
    auto *quotaBox = new QGroupBox(QStringLiteral("配额与解析"), finishPage);
    auto *form = new QFormLayout(quotaBox);
    m_maxFileMb = new QSpinBox(quotaBox);
    m_maxFileMb->setRange(1, 10240);
    m_maxFileMb->setSuffix(QStringLiteral(" MiB"));
    m_maxFileMb->setValue(10);
    form->addRow(QStringLiteral("单文件大小上限"), m_maxFileMb);
    m_quotaMb = new QSpinBox(quotaBox);
    m_quotaMb->setRange(0, 1048576);
    m_quotaMb->setSpecialValueText(QStringLiteral("不限"));
    m_quotaMb->setSuffix(QStringLiteral(" MiB"));
    m_quotaMb->setValue(256);
    form->addRow(QStringLiteral("内容索引配额"), m_quotaMb);
    m_timeoutSecs = new QSpinBox(quotaBox);
    m_timeoutSecs->setRange(1, 600);
    m_timeoutSecs->setSuffix(QStringLiteral(" 秒"));
    m_timeoutSecs->setValue(10);
    form->addRow(QStringLiteral("单文件解析超时"), m_timeoutSecs);
    m_scanIntervalSecs = new QSpinBox(quotaBox);
    m_scanIntervalSecs->setRange(0, 86400);
    m_scanIntervalSecs->setSpecialValueText(QStringLiteral("仅启动/手动重扫"));
    m_scanIntervalSecs->setSuffix(QStringLiteral(" 秒"));
    m_scanIntervalSecs->setValue(60);
    form->addRow(QStringLiteral("周期重扫间隔"), m_scanIntervalSecs);
    m_workerMemoryMb = new QSpinBox(quotaBox);
    m_workerMemoryMb->setRange(32, 8192);
    m_workerMemoryMb->setSuffix(QStringLiteral(" MiB"));
    m_workerMemoryMb->setValue(256);
    form->addRow(QStringLiteral("解析进程内存上限"), m_workerMemoryMb);
    m_workers = new QSpinBox(quotaBox);
    m_workers->setRange(1, 16);
    m_workers->setValue(2);
    form->addRow(QStringLiteral("解析并发数"), m_workers);
    m_workerNice = new QSpinBox(quotaBox);
    m_workerNice->setRange(0, 19);
    m_workerNice->setValue(10);
    form->addRow(QStringLiteral("解析进程 nice（0-19）"), m_workerNice);
    m_throttleMs = new QSpinBox(quotaBox);
    m_throttleMs->setRange(0, 60000);
    m_throttleMs->setSuffix(QStringLiteral(" ms"));
    m_throttleMs->setValue(0);
    form->addRow(QStringLiteral("文件间限速间隔"), m_throttleMs);
    finishLayout->addWidget(quotaBox);

    auto *optionsBox = new QGroupBox(QStringLiteral("附加选项"), finishPage);
    auto *optionsLayout = new QVBoxLayout(optionsBox);
    m_autostart = new QCheckBox(QStringLiteral("登录桌面时自动启动（驻留系统托盘）"), optionsBox);
    m_autostart->setChecked(true);
    optionsLayout->addWidget(m_autostart);
    m_appEntry = new QCheckBox(QStringLiteral("创建桌面应用菜单入口和图标"), optionsBox);
    const QString appDir = QCoreApplication::applicationDirPath();
    m_appEntryAvailable = QFileInfo(appDir + QStringLiteral("/scripts/install_app_entry.sh")).isFile();
    if (m_appEntryAvailable) {
        m_appEntry->setChecked(true);
    } else {
        m_appEntry->setChecked(false);
        m_appEntry->setEnabled(false);
        m_appEntry->setText(QStringLiteral("创建桌面应用菜单入口和图标（当前目录未找到 scripts/install_app_entry.sh）"));
    }
    optionsLayout->addWidget(m_appEntry);
    finishLayout->addWidget(optionsBox);

    m_summary = new QLabel(finishPage);
    m_summary->setWordWrap(true);
    m_summary->setTextInteractionFlags(Qt::TextSelectableByMouse);
    finishLayout->addWidget(m_summary);
    finishLayout->addStretch(1);
    addPage(finishPage);

    connect(addRootButton, &QPushButton::clicked, this, &SetupWizard::addRootDir);
    connect(removeRootButton, &QPushButton::clicked, this, &SetupWizard::removeRootDir);
    connect(addContentButton, &QPushButton::clicked, this, &SetupWizard::addContentDir);
    connect(removeContentButton, &QPushButton::clicked, this, &SetupWizard::removeContentDir);
    connect(m_rootsList, &QListWidget::itemSelectionChanged, this, &SetupWizard::updateHints);
    connect(m_contentDirsList, &QListWidget::itemSelectionChanged, this, &SetupWizard::updateHints);
    connect(m_contentEnabled, &QCheckBox::toggled, this, &SetupWizard::updateHints);
    connect(m_typesList, &QListWidget::itemChanged, this, [this](QListWidgetItem *) { updateHints(); });

    loadAppConfig(m_configPath, &m_loaded);
    fillWidgets(m_loaded);
    updateHints();
}

void SetupWizard::fillWidgets(const AppConfig &config)
{
    for (const QString &root : config.roots) {
        addUniqueItem(m_rootsList, root);
    }
    if (m_rootsList->count() == 0) {
        for (const QString &suggestion : defaultRootSuggestions()) {
            addUniqueItem(m_rootsList, suggestion);
        }
    }
    for (const QString &dir : config.contentDirs) {
        addUniqueItem(m_contentDirsList, dir);
    }
    m_contentEnabled->setChecked(config.contentEnabled);
    m_maxFileMb->setValue(bytesToMb(config.maxFileSizeBytes, 1, 10240));
    m_quotaMb->setValue(bytesToMb(config.maxIndexBytes, 0, 1048576));
    m_timeoutSecs->setValue(qBound(1, config.parseTimeoutSecs, 600));
    m_scanIntervalSecs->setValue(qBound(0, config.scanIntervalSecs, 86400));
    m_workerMemoryMb->setValue(qBound(32, config.workerMemoryMb, 8192));
    m_workers->setValue(qBound(1, config.workers, 16));
    m_workerNice->setValue(qBound(0, config.workerNice, 19));
    m_throttleMs->setValue(qBound(0, config.throttleMs, 60000));
    const bool useAllTypes = config.types.isEmpty();
    for (int i = 0; i < m_typesList->count(); ++i) {
        QListWidgetItem *item = m_typesList->item(i);
        const QString ext = item->data(Qt::UserRole).toString();
        item->setCheckState(useAllTypes || config.types.contains(ext) ? Qt::Checked : Qt::Unchecked);
    }
}

QStringList SetupWizard::selectedTypes() const
{
    QStringList types;
    for (int i = 0; i < m_typesList->count(); ++i) {
        const QListWidgetItem *item = m_typesList->item(i);
        if (item->checkState() == Qt::Checked) {
            types.append(item->data(Qt::UserRole).toString());
        }
    }
    return types;
}

bool SetupWizard::isInsideAnyRoot(const QString &path) const
{
    QStringList roots;
    for (int i = 0; i < m_rootsList->count(); ++i) {
        roots.append(m_rootsList->item(i)->text());
    }
    return pathWithinAnyRoot(roots, path);
}

void SetupWizard::addRootDir()
{
    const QString start = (m_rootsList->count() > 0)
        ? expandUserPath(m_rootsList->item(m_rootsList->count() - 1)->text())
        : QDir::homePath();
    const QString directory = QFileDialog::getExistingDirectory(this, QStringLiteral("选择索引根目录"), start);
    if (!directory.isEmpty()) {
        addUniqueItem(m_rootsList, directory);
        updateHints();
    }
}

void SetupWizard::removeRootDir()
{
    const QList<QListWidgetItem *> selected = m_rootsList->selectedItems();
    for (QListWidgetItem *item : selected) {
        delete m_rootsList->takeItem(m_rootsList->row(item));
    }
    updateHints();
}

void SetupWizard::addContentDir()
{
    const QString start = (m_contentDirsList->count() > 0)
        ? expandUserPath(m_contentDirsList->item(m_contentDirsList->count() - 1)->text())
        : (m_rootsList->count() > 0 ? expandUserPath(m_rootsList->item(0)->text()) : QDir::homePath());
    const QString directory = QFileDialog::getExistingDirectory(this, QStringLiteral("选择内容目录"), start);
    if (!directory.isEmpty()) {
        addUniqueItem(m_contentDirsList, directory);
        updateHints();
    }
}

void SetupWizard::removeContentDir()
{
    const QList<QListWidgetItem *> selected = m_contentDirsList->selectedItems();
    for (QListWidgetItem *item : selected) {
        delete m_contentDirsList->takeItem(m_contentDirsList->row(item));
    }
    updateHints();
}

QString SetupWizard::validatePageOne(QString *error) const
{
    if (m_rootsList->count() == 0) {
        *error = QStringLiteral("请至少添加一个索引根目录。");
        return *error;
    }
    for (int i = 0; i < m_rootsList->count(); ++i) {
        const QString raw = m_rootsList->item(i)->text();
        if (!QFileInfo(expandUserPath(raw)).isDir()) {
            *error = QStringLiteral("索引根目录不存在或不是目录：%1").arg(raw);
            return *error;
        }
    }
    error->clear();
    return QString();
}

QString SetupWizard::validatePageTwo(QString *error) const
{
    if (!m_contentEnabled->isChecked()) {
        error->clear();
        return QString();
    }
    if (m_contentDirsList->count() == 0) {
        *error = QStringLiteral("已启用内容搜索，请至少添加一个内容目录。");
        return *error;
    }
    if (selectedTypes().isEmpty()) {
        *error = QStringLiteral("已启用内容搜索，请至少勾选一种索引类型。");
        return *error;
    }
    for (int i = 0; i < m_contentDirsList->count(); ++i) {
        const QString raw = m_contentDirsList->item(i)->text();
        if (!QFileInfo(expandUserPath(raw)).isDir()) {
            *error = QStringLiteral("内容目录不存在或不是目录：%1").arg(raw);
            return *error;
        }
    }
    error->clear();
    return QString();
}

void SetupWizard::updateHints()
{
    QStringList rootHints;
    if (m_rootsList->count() == 0) {
        rootHints << QStringLiteral("至少需要添加一个索引根目录。");
    }
    for (int i = 0; i < m_rootsList->count(); ++i) {
        const QString raw = m_rootsList->item(i)->text();
        if (!QFileInfo(expandUserPath(raw)).isDir()) {
            rootHints << QStringLiteral("索引根目录不存在：%1").arg(raw);
        }
    }
    m_rootsHint->setText(rootHints.join(QLatin1Char('\n')));

    QStringList contentHints;
    if (m_contentEnabled->isChecked()) {
        if (m_contentDirsList->count() == 0) {
            contentHints << QStringLiteral("已启用内容搜索，请至少添加一个内容目录。");
        }
        if (selectedTypes().isEmpty()) {
            contentHints << QStringLiteral("请至少勾选一种索引类型。");
        }
        for (int i = 0; i < m_contentDirsList->count(); ++i) {
            const QString raw = m_contentDirsList->item(i)->text();
            if (!QFileInfo(expandUserPath(raw)).isDir()) {
                contentHints << QStringLiteral("内容目录不存在：%1").arg(raw);
            } else if (!isInsideAnyRoot(raw)) {
                contentHints << QStringLiteral("内容目录不在索引根目录内：%1（只能通过 content 命令查询）").arg(raw);
            }
        }
    }
    m_contentHint->setText(contentHints.join(QLatin1Char('\n')));
}

void SetupWizard::updateSummary()
{
    if (!m_summary) {
        return;
    }
    QStringList lines;
    lines << QStringLiteral("配置文件：%1").arg(m_configPath.toHtmlEscaped());
    lines << QStringLiteral("索引根目录（%1 个）：").arg(m_rootsList->count());
    for (int i = 0; i < m_rootsList->count(); ++i) {
        lines << QStringLiteral("　• %1").arg(m_rootsList->item(i)->text().toHtmlEscaped());
    }
    if (m_contentEnabled->isChecked()) {
        lines << QStringLiteral("内容搜索：启用，内容目录 %1 个，索引类型 %2 种")
                     .arg(m_contentDirsList->count())
                     .arg(selectedTypes().size());
        for (int i = 0; i < m_contentDirsList->count(); ++i) {
            lines << QStringLiteral("　• %1").arg(m_contentDirsList->item(i)->text().toHtmlEscaped());
        }
        lines << QStringLiteral("单文件上限 %1 MiB，内容配额 %2，解析超时 %3 秒")
                     .arg(m_maxFileMb->value())
                     .arg(m_quotaMb->value() == 0 ? QStringLiteral("不限")
                                                  : QStringLiteral("%1 MiB").arg(m_quotaMb->value()))
                     .arg(m_timeoutSecs->value());
    } else {
        lines << QStringLiteral("内容搜索：未启用（只索引文件名）");
    }
    lines << QStringLiteral("完成后会启动守护进程并建立索引，首次扫描可能需要几秒。");
    m_summary->setText(lines.join(QStringLiteral("<br>")));
}

void SetupWizard::buildConfig(AppConfig *config) const
{
    config->prefixLines = m_loaded.prefixLines;
    config->generalLines = m_loaded.generalLines;
    config->roots.clear();
    for (int i = 0; i < m_rootsList->count(); ++i) {
        config->roots.append(m_rootsList->item(i)->text().trimmed());
    }
    config->contentDirs.clear();
    for (int i = 0; i < m_contentDirsList->count(); ++i) {
        config->contentDirs.append(m_contentDirsList->item(i)->text().trimmed());
    }
    config->contentEnabled = m_contentEnabled->isChecked();
    config->types = selectedTypes();
    if (config->types.isEmpty()) {
        config->types = allContentTypeExtensions();
    }
    config->maxFileSizeBytes = static_cast<qint64>(m_maxFileMb->value()) * kMiB;
    config->maxIndexBytes = static_cast<qint64>(m_quotaMb->value()) * kMiB;
    config->parseTimeoutSecs = m_timeoutSecs->value();
    config->scanIntervalSecs = m_scanIntervalSecs->value();
    config->workerMemoryMb = m_workerMemoryMb->value();
    config->workers = m_workers->value();
    config->workerNice = m_workerNice->value();
    config->throttleMs = m_throttleMs->value();
}

void SetupWizard::initializePage(int id)
{
    QWizard::initializePage(id);
    updateSummary();
}

bool SetupWizard::validateCurrentPage()
{
    const int id = currentId();
    if (id == 1) {
        QString error;
        validatePageOne(&error);
        if (!error.isEmpty()) {
            QMessageBox::warning(this, QStringLiteral("索引目录"), error);
            return false;
        }
    } else if (id == 2) {
        QString error;
        validatePageTwo(&error);
        if (!error.isEmpty()) {
            QMessageBox::warning(this, QStringLiteral("内容搜索"), error);
            return false;
        }
    } else if (id == 3) {
        QString error;
        validatePageOne(&error);
        if (error.isEmpty()) {
            validatePageTwo(&error);
        }
        if (!error.isEmpty()) {
            QMessageBox::warning(this, QStringLiteral("配置校验"), error);
            return false;
        }
        if (m_contentEnabled->isChecked()) {
            for (int i = 0; i < m_contentDirsList->count(); ++i) {
                if (!isInsideAnyRoot(m_contentDirsList->item(i)->text())) {
                    const QMessageBox::StandardButton answer = QMessageBox::question(
                        this,
                        QStringLiteral("内容目录不在索引根目录内"),
                        QStringLiteral("有内容目录不在索引根目录内，内容命中只能通过 ksearchctl content / 内容接口查询，"
                                       "不会出现在普通搜索中。\n\n仍然保存吗？"),
                        QMessageBox::Yes | QMessageBox::No,
                        QMessageBox::No);
                    if (answer != QMessageBox::Yes) {
                        return false;
                    }
                    break;
                }
            }
        }
        AppConfig config;
        buildConfig(&config);
        if (!saveAppConfig(m_configPath, config, &error)) {
            QMessageBox::warning(this, QStringLiteral("保存配置"), error);
            return false;
        }
        m_saved = true;

        QStringList warnings;
        if (m_appEntry && m_appEntry->isChecked() && m_appEntryAvailable) {
            QString appError;
            if (!installAppMenuEntry(&appError)) {
                warnings << QStringLiteral("应用菜单入口安装失败：%1").arg(appError);
            }
        }
        QString autoError;
        if (!setGuiAutostart(m_autostart && m_autostart->isChecked(), &autoError)) {
            warnings << QStringLiteral("开机自启动设置失败：%1").arg(autoError);
        }
        if (!warnings.isEmpty()) {
            QMessageBox::warning(this, QStringLiteral("引导完成（部分附加选项失败）"),
                                 warnings.join(QLatin1Char('\n')));
        }
    }
    return true;
}
