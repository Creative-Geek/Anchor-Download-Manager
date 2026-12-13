#include "SingleInstance.h"

#include <QAbstractSocket>
#include <QLocalSocket>

SingleInstance::SingleInstance(const QString &key, QObject *parent)
    : QObject(parent)
    , m_key(key)
{
    m_primary = m_server.listen(m_key);
    if (!m_primary && m_server.serverError() == QAbstractSocket::AddressInUseError) {
        QLocalSocket probe;
        probe.connectToServer(m_key);
        if (!probe.waitForConnected(200)) {
            // The previous process is gone but its socket is still there.
            QLocalServer::removeServer(m_key);
            m_primary = m_server.listen(m_key);
        }
    }

    if (m_primary) {
        connect(&m_server, &QLocalServer::newConnection, this,
                &SingleInstance::onNewConnection);
    }
}

void SingleInstance::notifyPrimary()
{
    notify(m_key);
}

bool SingleInstance::notify(const QString &key)
{
    QLocalSocket socket;
    socket.connectToServer(key);
    if (!socket.waitForConnected(500)) {
        return false;
    }
    socket.write("show\n");
    socket.flush();
    socket.waitForBytesWritten(500);
    socket.disconnectFromServer();
    return true;
}

void SingleInstance::onNewConnection()
{
    while (QLocalSocket *socket = m_server.nextPendingConnection()) {
        connect(socket, &QLocalSocket::disconnected, socket, &QLocalSocket::deleteLater);
        if (socket->waitForReadyRead(200)) {
            const QByteArray request = socket->readAll();
            if (request.contains("show")) {
                emit showRequested();
            }
        }
        socket->disconnectFromServer();
    }
}
