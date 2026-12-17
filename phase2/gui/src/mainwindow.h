#pragma once

#include <QMainWindow>
#include <QSystemTrayIcon>
#include <QVector>

#include "daemonclient.h"

class QAction;
class QLabel;
class QLineEdit;
class QStandardItemModel;
class QTableView;
class QTimer;
class QToolButton;
class Hotkey;

class MainWindow : public QMainWindow {
    Q_OBJECT
public:
    explicit MainWindow(DaemonClient *client, bool enableHotkey, QWidget *parent = nullptr);
    ~MainWindow() override;

    void setQueryAndRun(const QString &pattern);
    int resultCount() const { return m_results.size(); }
    QString firstResultPath() const;
    bool trayAvailable() const { return m_trayAvailable; }

public slots:
    void showFromHotkey();

protected:
    void closeEvent(QCloseEvent *event) override;

private slots:
    void runQuery();
    void onDoubleClicked(const QModelIndex &index);
    void onContextMenu(const QPoint &position);
    void onTrayActivated(QSystemTrayIcon::ActivationReason reason);
    void openSelected();
    void revealSelected();
    void copySelectedPath();
    void copySelectedName();
    void toggleAutostart(bool enabled);
    void quitApplication();

private:
    void buildUi();
    void buildMenus();
    void setupTray();
    void populate();
    int selectedRow() const;
    void openPath(const QString &path);
    void revealPath(const QString &path);
    QString autostartFilePath() const;
    bool autostartEnabled() const;

    DaemonClient *m_client = nullptr;
    QLineEdit *m_search = nullptr;
    QTableView *m_table = nullptr;
    QStandardItemModel *m_model = nullptr;
    QLabel *m_status = nullptr;
    QTimer *m_debounce = nullptr;
    QToolButton *m_menuButton = nullptr;
    QSystemTrayIcon *m_tray = nullptr;
    QAction *m_autostartAction = nullptr;
    QAction *m_quitAction = nullptr;
    QAction *m_showAction = nullptr;
    Hotkey *m_hotkey = nullptr;
    QVector<SearchResult> m_results;
    bool m_trayAvailable = false;
    bool m_allowQuit = false;
};
