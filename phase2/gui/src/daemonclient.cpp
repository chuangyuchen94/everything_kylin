#include "daemonclient.h"

#include <QFile>
#include <cerrno>
#include <cstring>
#include <sys/socket.h>
#include <sys/time.h>
#include <sys/un.h>
#include <unistd.h>

DaemonClient::DaemonClient(const QString &socketPath)
    : m_socketPath(socketPath)
{
}

bool DaemonClient::canConnect() const
{
    const QByteArray pathBytes = QFile::encodeName(m_socketPath);
    struct sockaddr_un address;
    std::memset(&address, 0, sizeof(address));
    address.sun_family = AF_UNIX;
    if (pathBytes.size() >= static_cast<int>(sizeof(address.sun_path))) {
        return false;
    }
    std::memcpy(address.sun_path, pathBytes.constData(), static_cast<size_t>(pathBytes.size()));
    const int fd = ::socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        return false;
    }
    const int result = ::connect(fd, reinterpret_cast<struct sockaddr *>(&address), sizeof(address));
    ::close(fd);
    return result == 0;
}

QByteArray DaemonClient::hexEncode(const QByteArray &bytes)
{
    static const char digits[] = "0123456789abcdef";
    QByteArray out;
    out.reserve(bytes.size() * 2);
    for (char ch : bytes) {
        const unsigned char byte = static_cast<unsigned char>(ch);
        out.append(digits[byte >> 4]);
        out.append(digits[byte & 0x0f]);
    }
    return out;
}

QByteArray DaemonClient::hexDecode(const QByteArray &text, bool *ok)
{
    if (ok) {
        *ok = false;
    }
    if (text.size() % 2 != 0) {
        return QByteArray();
    }
    auto nibble = [](char ch) -> int {
        if (ch >= '0' && ch <= '9') return ch - '0';
        if (ch >= 'a' && ch <= 'f') return ch - 'a' + 10;
        if (ch >= 'A' && ch <= 'F') return ch - 'A' + 10;
        return -1;
    };
    QByteArray out;
    out.reserve(text.size() / 2);
    for (int i = 0; i < text.size(); i += 2) {
        const int high = nibble(text.at(i));
        const int low = nibble(text.at(i + 1));
        if (high < 0 || low < 0) {
            return QByteArray();
        }
        out.append(static_cast<char>((high << 4) | low));
    }
    if (ok) {
        *ok = true;
    }
    return out;
}

bool DaemonClient::exchange(const QByteArray &request, QByteArray *response, QString *error) const
{
    const QByteArray pathBytes = QFile::encodeName(m_socketPath);
    struct sockaddr_un address;
    std::memset(&address, 0, sizeof(address));
    address.sun_family = AF_UNIX;
    if (pathBytes.size() >= static_cast<int>(sizeof(address.sun_path))) {
        if (error) *error = QStringLiteral("socket 路径过长");
        return false;
    }
    std::memcpy(address.sun_path, pathBytes.constData(), static_cast<size_t>(pathBytes.size()));

    const int fd = ::socket(AF_UNIX, SOCK_STREAM, 0);
    if (fd < 0) {
        if (error) *error = QString::fromLocal8Bit(std::strerror(errno));
        return false;
    }

    struct timeval sendTimeout;
    sendTimeout.tv_sec = 10;
    sendTimeout.tv_usec = 0;
    struct timeval recvTimeout;
    recvTimeout.tv_sec = 60;
    recvTimeout.tv_usec = 0;
    ::setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &sendTimeout, sizeof(sendTimeout));
    ::setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &recvTimeout, sizeof(recvTimeout));

    if (::connect(fd, reinterpret_cast<struct sockaddr *>(&address), sizeof(address)) != 0) {
        const QString message = QString::fromLocal8Bit(std::strerror(errno));
        ::close(fd);
        if (error) *error = QStringLiteral("无法连接守护进程: %1").arg(message);
        return false;
    }

    QByteArray payload = request;
    payload.append('\n');
    int sent = 0;
    while (sent < payload.size()) {
        const ssize_t n = ::send(fd, payload.constData() + sent, static_cast<size_t>(payload.size() - sent), MSG_NOSIGNAL);
        if (n <= 0) {
            const QString message = QString::fromLocal8Bit(std::strerror(errno));
            ::close(fd);
            if (error) *error = QStringLiteral("发送请求失败: %1").arg(message);
            return false;
        }
        sent += static_cast<int>(n);
    }

    QByteArray data;
    char buffer[8192];
    while (true) {
        const ssize_t n = ::recv(fd, buffer, sizeof(buffer), 0);
        if (n > 0) {
            data.append(buffer, static_cast<int>(n));
            if (data.size() > 64 * 1024 * 1024) {
                ::close(fd);
                if (error) *error = QStringLiteral("响应过大");
                return false;
            }
        } else if (n == 0) {
            break;
        } else {
            if (errno == EINTR) {
                continue;
            }
            const QString message = QString::fromLocal8Bit(std::strerror(errno));
            ::close(fd);
            if (error) *error = QStringLiteral("读取响应失败: %1").arg(message);
            return false;
        }
    }
    ::close(fd);
    *response = data;
    return true;
}

bool DaemonClient::status(QStringList *lines, QString *error) const
{
    lines->clear();
    QByteArray response;
    if (!exchange(QByteArrayLiteral("STATUS"), &response, error)) {
        return false;
    }
    const QList<QByteArray> rows = response.split('\n');
    bool sawOk = false;
    bool sawEnd = false;
    for (const QByteArray &rawLine : rows) {
        const QByteArray line = rawLine.trimmed();
        if (line.isEmpty()) {
            continue;
        }
        if (line.startsWith("ERR ")) {
            if (error) *error = QString::fromUtf8(line.mid(4));
            return false;
        }
        if (line == "OK") {
            sawOk = true;
            continue;
        }
        if (line == "END") {
            sawEnd = true;
            break;
        }
        if (sawOk) {
            lines->append(QString::fromUtf8(line));
        }
    }
    if (!sawOk || !sawEnd) {
        if (error) *error = QStringLiteral("守护进程状态响应不完整");
        return false;
    }
    return true;
}

bool DaemonClient::reloadConfig(QString *error) const
{
    QByteArray response;
    if (!exchange(QByteArrayLiteral("RELOAD"), &response, error)) {
        return false;
    }
    const QList<QByteArray> lines = response.split('\n');
    for (const QByteArray &rawLine : lines) {
        const QByteArray line = rawLine.trimmed();
        if (line.startsWith("ERR ")) {
            if (error) *error = QString::fromUtf8(line.mid(4));
            return false;
        }
        if (line.startsWith("OK")) {
            return true;
        }
    }
    if (error) *error = QStringLiteral("守护进程重载响应不完整");
    return false;
}

bool DaemonClient::shutdown(QString *error) const
{
    QByteArray response;
    if (!exchange(QByteArrayLiteral("SHUTDOWN"), &response, error)) {
        return false;
    }
    const QList<QByteArray> lines = response.split('\n');
    for (const QByteArray &rawLine : lines) {
        const QByteArray line = rawLine.trimmed();
        if (line.startsWith("ERR ")) {
            if (error) *error = QString::fromUtf8(line.mid(4));
            return false;
        }
        if (line.startsWith("OK")) {
            return true;
        }
    }
    if (error) *error = QStringLiteral("守护进程关闭响应不完整");
    return false;
}

bool DaemonClient::preview(const QString &path, const QString &query, QString *text, QString *error) const
{
    text->clear();
    QByteArray request = QByteArrayLiteral("PREVIEW ") + hexEncode(QFile::encodeName(path));
    if (!query.trimmed().isEmpty()) {
        request += ' ';
        request += hexEncode(query.toUtf8());
    }
    QByteArray response;
    if (!exchange(request, &response, error)) {
        return false;
    }
    const QList<QByteArray> lines = response.split('\n');
    for (const QByteArray &rawLine : lines) {
        const QByteArray line = rawLine.trimmed();
        if (line.isEmpty()) {
            continue;
        }
        if (line.startsWith("ERR ")) {
            if (error) *error = QString::fromUtf8(line.mid(4));
            return false;
        }
        if (line.startsWith("OK ")) {
            bool ok = false;
            const QByteArray bytes = hexDecode(line.mid(3), &ok);
            if (!ok) {
                if (error) *error = QStringLiteral("守护进程预览响应格式错误");
                return false;
            }
            *text = QString::fromUtf8(bytes);
            return true;
        }
        if (line == "OK") {
            return true;
        }
    }
    if (error) *error = QStringLiteral("守护进程预览响应不完整");
    return false;
}

bool DaemonClient::contentReset(QString *error) const
{
    QByteArray response;
    if (!exchange(QByteArrayLiteral("CONTENT_RESET"), &response, error)) {
        return false;
    }
    const QList<QByteArray> lines = response.split('\n');
    for (const QByteArray &rawLine : lines) {
        const QByteArray line = rawLine.trimmed();
        if (line.startsWith("ERR ")) {
            if (error) *error = QString::fromUtf8(line.mid(4));
            return false;
        }
        if (line.startsWith("OK")) {
            return true;
        }
    }
    if (error) *error = QStringLiteral("守护进程重置响应不完整");
    return false;
}

bool DaemonClient::search(const QString &query,
                          int limit,
                          int threads,
                          QVector<SearchResult> *results,
                          QString *error) const
{
    results->clear();
    const QByteArray request = QByteArray("SEARCH ")
        + QByteArray::number(limit) + ' '
        + QByteArray::number(threads) + ' '
        + hexEncode(QFile::encodeName(query));

    QByteArray response;
    if (!exchange(request, &response, error)) {
        return false;
    }

    const QList<QByteArray> lines = response.split('\n');
    bool sawEnd = false;
    bool ok = true;
    for (const QByteArray &rawLine : lines) {
        const QByteArray line = rawLine.trimmed();
        if (line.isEmpty()) {
            continue;
        }
        if (line.startsWith("ERR ")) {
            if (error) *error = QString::fromUtf8(line.mid(4));
            return false;
        }
        if (line == "END") {
            sawEnd = true;
            break;
        }
        if (!line.startsWith("HIT ")) {
            continue;
        }
        const QList<QByteArray> fields = line.split(' ');
        if (fields.size() != 6) {
            continue;
        }
        SearchResult result;
        result.isDir = fields.at(1) == "dir";
        result.size = fields.at(2).toLongLong();
        result.mtimeNs = fields.at(3).toLongLong();
        result.fromDelta = fields.at(4) == "d";
        result.fromList = fields.at(4) == "e";
        const QByteArray pathBytes = hexDecode(fields.at(5), &ok);
        if (!ok) {
            continue;
        }
        result.path = QString::fromUtf8(pathBytes);
        results->append(result);
    }
    if (!sawEnd && ok) {
        if (error) *error = QStringLiteral("守护进程响应不完整");
        return false;
    }
    return true;
}
