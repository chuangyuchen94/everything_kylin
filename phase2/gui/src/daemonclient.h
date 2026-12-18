#pragma once

#include <QByteArray>
#include <QMetaType>
#include <QString>
#include <QStringList>
#include <QVector>

struct SearchResult {
    QString path;
    qint64 size = 0;
    qint64 mtimeNs = 0;
    bool fromDelta = false;
    bool fromList = false;
    bool isDir = false;
};
Q_DECLARE_METATYPE(SearchResult)

class DaemonClient {
public:
    explicit DaemonClient(const QString &socketPath);

    const QString &socketPath() const { return m_socketPath; }
    bool canConnect() const;

    bool search(const QString &query,
                int limit,
                int threads,
                QVector<SearchResult> *results,
                QString *error) const;

    bool status(QStringList *lines, QString *error) const;
    bool preview(const QString &path, const QString &query, QString *text, QString *error) const;
    bool contentReset(QString *error) const;
    bool reloadConfig(QString *error) const;
    bool shutdown(QString *error) const;

    static QByteArray hexEncode(const QByteArray &bytes);
    static QByteArray hexDecode(const QByteArray &text, bool *ok);

private:
    bool exchange(const QByteArray &request, QByteArray *response, QString *error) const;

    QString m_socketPath;
};
