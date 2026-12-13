#pragma once

#include <QLocalServer>
#include <QObject>
#include <QString>

/// Keeps one Qt client per user. A second launch asks the first to show its main window
/// and exits; it never starts a second host client or a second poll loop.
class SingleInstance : public QObject {
    Q_OBJECT
public:
    explicit SingleInstance(const QString &key, QObject *parent = nullptr);

    bool isPrimary() const { return m_primary; }
    void notifyPrimary();

    /// Ask the process that already owns `key` to show its window. Returns false when no
    /// listener answered; the caller still exits.
    static bool notify(const QString &key);

signals:
    void showRequested();

private slots:
    void onNewConnection();

private:
    QString m_key;
    QLocalServer m_server;
    bool m_primary = false;
};
