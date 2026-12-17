#include "queryworker.h"

#include <QElapsedTimer>

QueryWorker::QueryWorker(const QString &socketPath, QObject *parent)
    : QObject(parent)
    , m_socketPath(socketPath)
{
}

void QueryWorker::run(quint64 sequence, const QString &query, int limit)
{
    QElapsedTimer timer;
    timer.start();
    DaemonClient client(m_socketPath);
    QVector<SearchResult> results;
    QString error;
    const bool ok = client.search(query, limit, 0, &results, &error);
    if (!ok && error.isEmpty()) {
        error = QStringLiteral("查询失败");
    }
    emit finished(sequence, results, timer.elapsed(), error);
}
