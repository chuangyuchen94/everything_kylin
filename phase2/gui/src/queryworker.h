#pragma once

#include <QObject>
#include <QString>
#include <QVector>

#include "daemonclient.h"

class QueryWorker : public QObject {
    Q_OBJECT
public:
    explicit QueryWorker(const QString &socketPath, QObject *parent = nullptr);

public slots:
    void run(quint64 sequence, const QString &query, int limit);

signals:
    void finished(quint64 sequence, QVector<SearchResult> results, qint64 elapsedMs, QString error);

private:
    QString m_socketPath;
};
