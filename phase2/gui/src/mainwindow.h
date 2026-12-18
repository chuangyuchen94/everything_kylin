#pragma once

#include <QElapsedTimer>
#include <QMainWindow>
#include <QStringList>
#include <QSystemTrayIcon>
#include <QVector>

#include "daemonclient.h"

class QAction;
class QComboBox;
class QLabel;
class QLineEdit;
class QListWidget;
class QListWidgetItem;
class QMenu;
class QStandardItemModel;
class QTableView;
class QTextBrowser;
class QThread;
class QTimer;
class QToolButton;
class Hotkey;
class QueryWorker;

struct GuiStartup {
    QString daemonPath;
    QString daemonConfig;
    bool autoLaunchDaemon = true;
};

class MainWindow : public QMainWindow {
    Q_OBJECT
public:
    explicit MainWindow(DaemonClient *client,
                        bool enableHotkey,
                        const GuiStartup &startup = GuiStartup(),
                        QWidget *parent = nullptr);
    ~MainWindow() override;

    void setQueryAndRun(const QString &pattern);
    void setQueryAsync(const QString &pattern);
    bool queryIdle() const { return !m_pending && !m_queryInFlight; }
    int resultCount() const { return m_results.size(); }
    QString firstResultPath() const;
    bool trayAvailable() const { return m_trayAvailable; }
    bool daemonReady() const;

signals:
    void queryRequested(quint64 sequence, const QString &query, int limit);

public slots:
    void showFromHotkey();

protected:
    void closeEvent(QCloseEvent *event) override;

private slots:
    void runQuery();
    void requestQuery();
    void dispatchPending();
    void onQueryFinished(quint64 sequence, QVector<SearchResult> results, qint64 elapsedMs, QString error);
    void pollDaemonStart();
    void loadMore();
    void onHeaderClicked(int column);
    void onDoubleClicked(const QModelIndex &index);
    void onContextMenu(const QPoint &position);
    void onTrayActivated(QSystemTrayIcon::ActivationReason reason);
    void onFiltersChanged();
    void clearFilters();
    void onHistoryClicked(QListWidgetItem *item);
    void clearHistory();
    void updatePreview();
    void showProperties();
    void moveSelectedToTrash();
    void deleteSelectedPermanently();
    void manageSavedSearches();
    void showDiagnostics();
    void resetContentIndex();
    void openConfigDirectory();
    void openDataDirectory();
    void openSelected();
    void revealSelected();
    void copySelectedPath();
    void copySelectedName();
    void toggleAutostart(bool enabled);
    void showHelp();
    void quitApplication();

private:
    void buildUi();
    void buildMenus();
    void setupTray();
    void populate();
    void ensureDaemon();
    void populateSavedMenu();
    void saveCurrentSearch();
    void showContentCoverage();
    void showConfigWizard();
    void restartDaemon();
    QString configFilePath() const;
    void sortResults();
    void updateMoreButton();
    void refreshHistoryList();
    void addHistoryEntry(const QString &query);
    void resetFilterControls();
    QString effectiveQuery() const;
    QStringList filterTokens() const;
    void refreshAfterMutation();
    QVector<int> selectedRows() const;
    int selectedRow() const;
    void openPath(const QString &path);
    void revealPath(const QString &path);
    QString autostartFilePath() const;
    bool autostartEnabled() const;

    DaemonClient *m_client = nullptr;
    GuiStartup m_startup;
    QLineEdit *m_search = nullptr;
    QTableView *m_table = nullptr;
    QStandardItemModel *m_model = nullptr;
    QTextBrowser *m_preview = nullptr;
    QComboBox *m_typeFilter = nullptr;
    QComboBox *m_sizeFilter = nullptr;
    QComboBox *m_timeFilter = nullptr;
    QLineEdit *m_extFilter = nullptr;
    QListWidget *m_historyList = nullptr;
    QLabel *m_status = nullptr;
    QTimer *m_debounce = nullptr;
    QTimer *m_historyTimer = nullptr;
    QTimer *m_daemonPollTimer = nullptr;
    QToolButton *m_menuButton = nullptr;
    QToolButton *m_moreButton = nullptr;
    QMenu *m_savedMenu = nullptr;
    QSystemTrayIcon *m_tray = nullptr;
    QAction *m_autostartAction = nullptr;
    QAction *m_contentCoverageAction = nullptr;
    QAction *m_configWizardAction = nullptr;
    QAction *m_helpAction = nullptr;
    QAction *m_quitAction = nullptr;
    QAction *m_showAction = nullptr;
    Hotkey *m_hotkey = nullptr;
    QThread *m_queryThread = nullptr;
    QueryWorker *m_worker = nullptr;
    QVector<SearchResult> m_results;
    int m_requestedLimit = 100;
    int m_sortColumn = -1;
    Qt::SortOrder m_sortOrder = Qt::AscendingOrder;
    quint64 m_latestSequence = 0;
    bool m_queryInFlight = false;
    bool m_pending = false;
    QString m_pendingQuery;
    bool m_daemonStarting = false;
    QElapsedTimer m_daemonStartElapsed;
    bool m_trayAvailable = false;
    bool m_allowQuit = false;
};
