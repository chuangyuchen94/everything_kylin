#pragma once

#include <QObject>

class QSocketNotifier;

class Hotkey : public QObject {
    Q_OBJECT
public:
    explicit Hotkey(QObject *parent = nullptr);
    ~Hotkey() override;

    bool registerHotkey(QString *error = nullptr);

signals:
    void activated();

private slots:
    void onReadable();

private:
    void *m_display = nullptr;
    unsigned long m_root = 0;
    int m_keycode = 0;
    bool m_registered = false;
    QSocketNotifier *m_notifier = nullptr;
};
