#pragma once

#include <QByteArray>
#include <QString>
#include <QVector>

struct SearchResult {
    QString path;
    qint64 size = 0;
    qint64 mtimeNs = 0;
    bool fromDelta = false;
    bool isDir = false;
};

class DaemonClient {
public:
    explicit DaemonClient(const QString &socketPath);

    bool search(const QString &query,
                int limit,
                int threads,
                QVector<SearchResult> *results,
                QString *error) const;

    static QByteArray hexEncode(const QByteArray &bytes);
    static QByteArray hexDecode(const QByteArray &text, bool *ok);

private:
    bool exchange(const QByteArray &request, QByteArray *response, QString *error) const;

    QString m_socketPath;
};
