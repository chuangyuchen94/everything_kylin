#pragma once

#include <QDialog>
#include <QStringList>
#include <QWizard>

class QCheckBox;
class QLabel;
class QListWidget;
class QPushButton;
class QSpinBox;

/// 配置向导和首次安装引导共用的 INI 配置模型（保留 [general] 原始内容）。
struct AppConfig {
    QStringList prefixLines;
    QStringList generalLines;
    QStringList roots;
    bool contentEnabled = false;
    QStringList contentDirs;
    QStringList types; // 空表示默认全部支持类型
    qint64 maxFileSizeBytes = 10LL * 1024 * 1024;
    qint64 maxIndexBytes = 256LL * 1024 * 1024;
    int parseTimeoutSecs = 10;
    int scanIntervalSecs = 60;
    int workerMemoryMb = 256;
    int workers = 2;
    int workerNice = 10;
    int throttleMs = 0;
    bool existed = false;
};

bool loadAppConfig(const QString &path, AppConfig *config);
bool saveAppConfig(const QString &path, const AppConfig &config, QString *error);
QStringList allContentTypeExtensions();
QString expandUserPath(const QString &path);
bool pathWithinAnyRoot(const QStringList &roots, const QString &path);
QString defaultUserConfigPath();

/// 图形化配置向导：编辑索引根目录、内容搜索目录/类型、配额与解析参数，
/// 写回守护进程使用的 INI 配置文件（保留 [general] 原始内容）。
class ConfigWizard : public QDialog {
    Q_OBJECT
public:
    explicit ConfigWizard(const QString &configPath, QWidget *parent = nullptr);

    bool wasSaved() const { return m_saved; }
    QString configPath() const { return m_configPath; }

private slots:
    void addRootDir();
    void removeRootDir();
    void addContentDir();
    void removeContentDir();
    void updateHint();
    void saveConfig();

private:
    void loadExisting();
    bool isInsideAnyRoot(const QString &path) const;
    QStringList selectedTypes() const;
    bool validate(QString *error, bool *contentOutsideRoots) const;

    QString m_configPath;
    AppConfig m_loaded;
    bool m_saved = false;

    QListWidget *m_rootsList = nullptr;
    QPushButton *m_removeRootButton = nullptr;

    QCheckBox *m_contentEnabled = nullptr;
    QListWidget *m_contentDirsList = nullptr;
    QPushButton *m_removeContentDirButton = nullptr;
    QListWidget *m_typesList = nullptr;

    QSpinBox *m_maxFileMb = nullptr;
    QSpinBox *m_quotaMb = nullptr;
    QSpinBox *m_timeoutSecs = nullptr;
    QSpinBox *m_scanIntervalSecs = nullptr;
    QSpinBox *m_workerMemoryMb = nullptr;
    QSpinBox *m_workers = nullptr;
    QSpinBox *m_workerNice = nullptr;
    QSpinBox *m_throttleMs = nullptr;

    QLabel *m_hint = nullptr;
};

/// 首次安装/首次运行引导向导：欢迎 → 索引目录 → 内容搜索 → 配额/选项/完成。
/// 完成后保存配置，并按选项安装应用菜单入口、写入用户级开机自启。
class SetupWizard : public QWizard {
    Q_OBJECT
public:
    explicit SetupWizard(const QString &configPath, QWidget *parent = nullptr);

    bool wasSaved() const { return m_saved; }
    QString configPath() const { return m_configPath; }

protected:
    bool validateCurrentPage() override;
    void initializePage(int id) override;

private slots:
    void addRootDir();
    void removeRootDir();
    void addContentDir();
    void removeContentDir();
    void updateHints();

private:
    void fillWidgets(const AppConfig &config);
    QStringList selectedTypes() const;
    bool isInsideAnyRoot(const QString &path) const;
    QString validatePageOne(QString *error) const;
    QString validatePageTwo(QString *error) const;
    void buildConfig(AppConfig *config) const;
    void updateSummary();

    QString m_configPath;
    AppConfig m_loaded;
    bool m_saved = false;
    bool m_appEntryAvailable = false;

    QListWidget *m_rootsList = nullptr;
    QListWidget *m_contentDirsList = nullptr;
    QListWidget *m_typesList = nullptr;
    QCheckBox *m_contentEnabled = nullptr;
    QCheckBox *m_autostart = nullptr;
    QCheckBox *m_appEntry = nullptr;
    QLabel *m_rootsHint = nullptr;
    QLabel *m_contentHint = nullptr;
    QLabel *m_summary = nullptr;

    QSpinBox *m_maxFileMb = nullptr;
    QSpinBox *m_quotaMb = nullptr;
    QSpinBox *m_timeoutSecs = nullptr;
    QSpinBox *m_scanIntervalSecs = nullptr;
    QSpinBox *m_workerMemoryMb = nullptr;
    QSpinBox *m_workers = nullptr;
    QSpinBox *m_workerNice = nullptr;
    QSpinBox *m_throttleMs = nullptr;
};
