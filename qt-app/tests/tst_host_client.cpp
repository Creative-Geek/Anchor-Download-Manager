#include "tst_anchor_qt.h"

#include "HostClient.h"
#include "JobTableModel.h"

#include <QCoreApplication>
#include <QEventLoop>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QJsonObject>
#include <QLocalServer>
#include <QLocalSocket>
#include <QSharedPointer>
#include <QSignalSpy>
#include <QTemporaryDir>
#include <QTimer>
#include <QtTest>

void TestAnchorQt::hostClientHandshakesAndPolls()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());

    const QString serverName =
        QStringLiteral("anchor-qt-test-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));
    bool helloSeen = false;
    bool tokenMatched = false;
    QString lastJobAction;
    QString lastJobId;
    bool lastDeleteFile = false;

    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }

                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();

                    if (type == QStringLiteral("pause_job")
                        || type == QStringLiteral("resume_job")
                        || type == QStringLiteral("remove_job")) {
                        lastJobAction = type;
                        lastJobId = action.value(QStringLiteral("job_id")).toString();
                        lastDeleteFile = action.value(QStringLiteral("delete_file")).toBool();
                    }

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        helloSeen = true;
                        tokenMatched =
                            action.value(QStringLiteral("token")).toString()
                            == QStringLiteral("test-token");
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("get_settings")) {
                        QJsonObject settings;
                        settings.insert(QStringLiteral("debug_mode"), true);
                        settings.insert(QStringLiteral("max_conns_per_file"), 8);
                        response.insert(QStringLiteral("type"), QStringLiteral("settings"));
                        response.insert(QStringLiteral("settings"), settings);
                    } else if (type == QStringLiteral("list_jobs")) {
                        QJsonObject job;
                        job.insert(QStringLiteral("id"), QStringLiteral("job-1"));
                        job.insert(QStringLiteral("file_name"), QStringLiteral("file.zip"));
                        job.insert(QStringLiteral("state"), QStringLiteral("Downloading"));
                        job.insert(QStringLiteral("downloaded"), 256);
                        job.insert(QStringLiteral("total"), 1024);
                        job.insert(QStringLiteral("created_at"), 1000);
                        job.insert(QStringLiteral("last_activated"), 1010);
                        job.insert(QStringLiteral("started_at"), 1010);

                        QJsonArray jobs;
                        jobs.append(job);
                        response.insert(QStringLiteral("type"), QStringLiteral("job_list"));
                        response.insert(QStringLiteral("jobs"), jobs);
                    } else {
                        response.insert(QStringLiteral("type"), QStringLiteral("empty"));
                    }

                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact)
                                  + '\n');
                }
            });
        }
    });

    HostClient client;
    JobTableModel model;
    QObject::connect(&client, &HostClient::jobsUpdated, &model, &JobTableModel::setJobs);

    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);
    QTRY_COMPARE_WITH_TIMEOUT(model.rowCount(), 1, 3000);
    QVERIFY(helloSeen);
    QVERIFY(tokenMatched);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("job-1"));
    QCOMPARE(model.jobAt(0)->fileName, QStringLiteral("file.zip"));

    // ADR-0013's startup read: the settings answer arrives within the wait, and `debug_mode`
    // comes back from it. An idle client waits out its timeout and says so.
    client.getSettings();
    QVERIFY(client.waitForSettings(2000));
    QVERIFY(client.debugMode());
    HostClient idle;
    QVERIFY(!idle.waitForSettings(20));
    QVERIFY(!idle.debugMode());

    client.pauseJob(QStringLiteral("job-1"));
    QTRY_COMPARE_WITH_TIMEOUT(lastJobAction, QStringLiteral("pause_job"), 2000);
    QCOMPARE(lastJobId, QStringLiteral("job-1"));

    client.resumeJob(QStringLiteral("job-1"));
    QTRY_COMPARE_WITH_TIMEOUT(lastJobAction, QStringLiteral("resume_job"), 2000);
    QCOMPARE(lastJobId, QStringLiteral("job-1"));

    client.removeJob(QStringLiteral("job-1"), true);
    QTRY_COMPARE_WITH_TIMEOUT(lastJobAction, QStringLiteral("remove_job"), 2000);
    QCOMPARE(lastJobId, QStringLiteral("job-1"));
    QVERIFY(lastDeleteFile);

    server.close();
}

void TestAnchorQt::routinePollsAreQuietInTheLog()
{
    // P-27: two actions answer on a timer, several times a second, whether or not anything
    // happened — their request/reply pairs are a heartbeat, not news, and logging them buried the
    // one line that mattered. A handoff still shows itself in the log where it is acted on, so
    // silencing `pop_prompt` costs nothing. Everything else is logged on both legs.
    QVERIFY(HostClient::isRoutinePoll(QStringLiteral("list_jobs")));
    QVERIFY(HostClient::isRoutinePoll(QStringLiteral("pop_prompt")));
    QVERIFY(!HostClient::isRoutinePoll(QStringLiteral("probe")));
    QVERIFY(!HostClient::isRoutinePoll(QStringLiteral("add_job")));
    QVERIFY(!HostClient::isRoutinePoll(QStringLiteral("shutdown")));
}

void TestAnchorQt::nestedLoopDoesNotStallLaterReplies()
{
    // P-21's mechanism as a test. The window used to open the handoff's add dialog from inside the
    // socket's read slot (`pop_prompt`'s answer -> promptReceived -> showDownloadFileInfo ->
    // dialog.exec()). QIODevice does not re-emit readyRead while a slot that began in it is still
    // re-entering the event loop, so every later reply — the probe's, `check_target`'s, even
    // `list_jobs` — sat unread until the dialog closed. The owner's logs show it: the host answered
    // the probe in 38 ms and the window saw it 25-35 s later, right after the dialog was dismissed.
    // Add dialogs are modeless now (P-23), but a nested loop is still reachable (settings, message
    // boxes), so the property is kept: this test stands in for one and requires the answer inside it.
    qRegisterMetaType<ProbeResult>();
    qRegisterMetaType<DownloadPrompt>();

    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());

    const QString serverName =
        QStringLiteral("anchor-qt-nested-test-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));

    QLocalSocket *hostSide = nullptr;
    QJsonObject heldProbe;
    bool givePrompt = false;

    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            hostSide = socket;
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }

                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("list_jobs")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("job_list"));
                        response.insert(QStringLiteral("jobs"), QJsonArray());
                    } else if (type == QStringLiteral("probe")) {
                        // Held back: the test, not the clock, decides when this answer lands.
                        heldProbe = request;
                        continue;
                    } else if (type == QStringLiteral("pop_prompt")) {
                        if (givePrompt) {
                            // One handoff: the drain's next pop gets the empty answer.
                            givePrompt = false;
                            QJsonObject prompt;
                            prompt.insert(QStringLiteral("id"), QStringLiteral("prompt-1"));
                            prompt.insert(QStringLiteral("url"),
                                          QStringLiteral("https://example.com/browser.zip"));
                            prompt.insert(QStringLiteral("file_name"),
                                          QStringLiteral("browser.zip"));
                            response.insert(QStringLiteral("prompt"), prompt);
                        } else {
                            response.insert(QStringLiteral("prompt"), QJsonValue::Null);
                        }
                        response.insert(QStringLiteral("type"), QStringLiteral("prompt"));
                    } else {
                        response.insert(QStringLiteral("type"), QStringLiteral("empty"));
                    }

                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact) + '\n');
                }
            });
        }
    });

    HostClient client;
    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);

    QSignalSpy promptSpy(&client, &HostClient::promptReceived);

    bool probeAnswered = false;
    ProbeResult probeResult;
    QEventLoop *nestedLoop = nullptr;
    client.probe(QStringLiteral("https://example.com/big.iso"), QJsonObject(), QString(),
                 [&](const ProbeResult &result) {
                     probeResult = result;
                     probeAnswered = true;
                     if (nestedLoop) {
                         nestedLoop->quit();
                     }
                 });
    QTRY_VERIFY_WITH_TIMEOUT(!heldProbe.isEmpty(), 2000);

    bool timedOut = false;
    bool answeredInside = false;
    QObject::connect(&client, &HostClient::promptReceived, &client,
                     [&](const DownloadPrompt &) {
        // The add dialog's exec(), in miniature: a nested event loop that runs until the answer the
        // host already holds arrives, or the guard gives up and says so.
        QEventLoop loop;
        QTimer guard;
        guard.setSingleShot(true);
        QObject::connect(&guard, &QTimer::timeout, &loop, [&] {
            timedOut = true;
            loop.quit();
        });
        guard.start(1500);
        nestedLoop = &loop;

        const QJsonObject action = heldProbe.value(QStringLiteral("action")).toObject();
        QJsonObject result;
        result.insert(QStringLiteral("url"), action.value(QStringLiteral("url")));
        result.insert(QStringLiteral("final_url"), QStringLiteral("https://example.com/big.iso"));
        result.insert(QStringLiteral("file_name"), QStringLiteral("big.iso"));
        result.insert(QStringLiteral("total_len"), 1048576);
        result.insert(QStringLiteral("ranges_honoured"), true);
        result.insert(QStringLiteral("content_type"), QStringLiteral("application/octet-stream"));
        result.insert(QStringLiteral("error"), QJsonValue::Null);
        QJsonObject response = requestWithId(heldProbe);
        response.insert(QStringLiteral("type"), QStringLiteral("probe_result"));
        response.insert(QStringLiteral("result"), result);
        hostSide->write(QJsonDocument(response).toJson(QJsonDocument::Compact) + '\n');

        if (!probeAnswered) {
            loop.exec();
        }
        nestedLoop = nullptr;
        answeredInside = probeAnswered;
    });

    givePrompt = true;
    client.popPrompt();
    QTRY_COMPARE_WITH_TIMEOUT(promptSpy.count(), 1, 2000);
    QVERIFY2(!timedOut,
             "the probe answer was not delivered while the reply's own nested loop was running");
    QVERIFY(answeredInside);
    QVERIFY(probeAnswered);
    QCOMPARE(probeResult.fileName, QStringLiteral("big.iso"));

    server.close();
}

void TestAnchorQt::hostClientAddFlow()
{
    qRegisterMetaType<ProbeResult>();
    qRegisterMetaType<TargetCheck>();
    qRegisterMetaType<DownloadPrompt>();

    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());

    const QString serverName =
        QStringLiteral("anchor-qt-add-test-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));
    QJsonObject lastAction;
    int promptPopCount = 0;
    // Connections this server has accepted, so the test can say "the client never came back".
    int connections = 0;

    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            ++connections;
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }

                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();
                    if (type != QStringLiteral("list_jobs")
                        && type != QStringLiteral("hello")) {
                        lastAction = action;
                    }

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("list_jobs")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("job_list"));
                        response.insert(QStringLiteral("jobs"), QJsonArray());
                    } else if (type == QStringLiteral("probe")) {
                        QJsonObject result;
                        result.insert(QStringLiteral("url"),
                                      action.value(QStringLiteral("url")));
                        result.insert(QStringLiteral("final_url"),
                                      QStringLiteral("https://cdn.example.com/file.iso"));
                        result.insert(QStringLiteral("file_name"),
                                      QStringLiteral("file.iso"));
                        result.insert(QStringLiteral("total_len"), 1048576);
                        result.insert(QStringLiteral("ranges_honoured"), true);
                        result.insert(QStringLiteral("content_type"),
                                      QStringLiteral("application/octet-stream"));
                        result.insert(QStringLiteral("error"), QJsonValue::Null);
                        response.insert(QStringLiteral("type"),
                                        QStringLiteral("probe_result"));
                        response.insert(QStringLiteral("result"), result);
                    } else if (type == QStringLiteral("check_target")) {
                        QJsonObject result;
                        result.insert(QStringLiteral("dest_dir"),
                                      action.value(QStringLiteral("dest_dir")));
                        result.insert(QStringLiteral("file_name"),
                                      action.value(QStringLiteral("file_name")));
                        result.insert(QStringLiteral("exists"), true);
                        result.insert(QStringLiteral("existing_size"), 524288);
                        result.insert(QStringLiteral("suggested_name"),
                                      QStringLiteral("file_2.iso"));
                        result.insert(QStringLiteral("resumable_job_id"),
                                      QStringLiteral("job-old"));
                        result.insert(QStringLiteral("free_space"), 999999999);
                        response.insert(QStringLiteral("type"),
                                        QStringLiteral("target_check"));
                        response.insert(QStringLiteral("result"), result);
                    } else if (type == QStringLiteral("add_job")) {
                        response.insert(QStringLiteral("type"),
                                        QStringLiteral("job_added"));
                        response.insert(QStringLiteral("job_id"),
                                        QStringLiteral("job-new"));
                    } else if (type == QStringLiteral("pop_prompt")) {
                        ++promptPopCount;
                        // One prompt waits: the first pop answers empty, the second hands it
                        // over, and the drain's third pop answers empty again (P-23).
                        if (promptPopCount != 2) {
                            response.insert(QStringLiteral("prompt"), QJsonValue::Null);
                        } else {
                            QJsonObject prompt;
                            prompt.insert(QStringLiteral("id"),
                                          QStringLiteral("prompt-1"));
                            prompt.insert(QStringLiteral("url"),
                                          QStringLiteral("https://example.com/browser.zip"));
                            prompt.insert(QStringLiteral("file_name"),
                                          QStringLiteral("browser.zip"));
                            prompt.insert(QStringLiteral("dest_dir"),
                                          QStringLiteral("C:/Downloads"));
                            prompt.insert(QStringLiteral("headers"),
                                          QJsonObject{{QStringLiteral("Referer"),
                                                       QStringLiteral("https://example.com")}});
                            prompt.insert(QStringLiteral("cookies"),
                                          QStringLiteral("session=abc"));
                            response.insert(QStringLiteral("prompt"), prompt);
                        }
                        response.insert(QStringLiteral("type"),
                                        QStringLiteral("prompt"));
                    }

                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact)
                                  + '\n');
                }
            });
        }
    });

    HostClient client;
    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);

    QJsonObject headers{{QStringLiteral("Referer"), QStringLiteral("https://example.com")}};
    ProbeResult probe;
    bool probeAnswered = false;
    client.probe(QStringLiteral("https://example.com/file.iso"), headers,
                 QStringLiteral("session=abc"), [&](const ProbeResult &result) {
                     probe = result;
                     probeAnswered = true;
                 });
    QTRY_COMPARE_WITH_TIMEOUT(lastAction.value(QStringLiteral("type")).toString(),
                              QStringLiteral("probe"), 2000);
    QCOMPARE(lastAction.value(QStringLiteral("url")).toString(),
             QStringLiteral("https://example.com/file.iso"));
    QCOMPARE(lastAction.value(QStringLiteral("cookies")).toString(),
             QStringLiteral("session=abc"));
    QCOMPARE(lastAction.value(QStringLiteral("headers")).toObject(), headers);
    QTRY_VERIFY_WITH_TIMEOUT(probeAnswered, 2000);
    QCOMPARE(probe.url, QStringLiteral("https://example.com/file.iso"));
    QCOMPARE(probe.fileName, QStringLiteral("file.iso"));
    QCOMPARE(probe.finalUrl, QStringLiteral("https://cdn.example.com/file.iso"));
    QVERIFY(probe.totalLen.has_value());
    QCOMPARE(*probe.totalLen, qint64(1048576));
    QVERIFY(probe.rangesHonoured);
    QVERIFY(probe.succeeded());

    TargetCheck target;
    QString targetError = QStringLiteral("not answered");
    bool targetAnswered = false;
    client.checkTarget(QStringLiteral("C:/Downloads"), QStringLiteral("file.iso"),
                       [&](const TargetCheck &check, const QString &error) {
                           target = check;
                           targetError = error;
                           targetAnswered = true;
                       });
    QTRY_COMPARE_WITH_TIMEOUT(lastAction.value(QStringLiteral("type")).toString(),
                              QStringLiteral("check_target"), 2000);
    QCOMPARE(lastAction.value(QStringLiteral("dest_dir")).toString(),
             QStringLiteral("C:/Downloads"));
    QTRY_VERIFY_WITH_TIMEOUT(targetAnswered, 2000);
    QVERIFY2(targetError.isEmpty(), qPrintable(targetError));
    QVERIFY(target.exists);
    QCOMPARE(target.suggestedName, QStringLiteral("file_2.iso"));
    QCOMPARE(target.resumableJobId, QStringLiteral("job-old"));
    QVERIFY(target.freeSpace.has_value());
    QCOMPARE(*target.freeSpace, qint64(999999999));

    QString addedJobId;
    QString addError = QStringLiteral("not answered");
    bool addAnswered = false;
    AddRequest request;
    request.url = QStringLiteral("https://example.com/file.iso");
    request.destDir = QStringLiteral("C:/Downloads");
    request.fileName = QStringLiteral("file_2.iso");
    request.headers = headers;
    request.cookies = QStringLiteral("session=abc");
    request.existsPolicy = QStringLiteral("rename");
    request.paused = true;
    client.addJob(request, [&](const QString &jobId, const QJsonObject &, const QString &error) {
        addedJobId = jobId;
        addError = error;
        addAnswered = true;
    });
    QTRY_COMPARE_WITH_TIMEOUT(lastAction.value(QStringLiteral("type")).toString(),
                              QStringLiteral("add_job"), 2000);
    QCOMPARE(lastAction.value(QStringLiteral("exists_policy")).toString(),
             QStringLiteral("rename"));
    QVERIFY(lastAction.value(QStringLiteral("paused")).toBool());
    QCOMPARE(lastAction.value(QStringLiteral("headers")).toObject(), headers);
    QTRY_VERIFY_WITH_TIMEOUT(addAnswered, 2000);
    QVERIFY2(addError.isEmpty(), qPrintable(addError));
    QCOMPARE(addedJobId, QStringLiteral("job-new"));

    QSignalSpy promptSpy(&client, &HostClient::promptReceived);
    // An empty queue answers `pop_prompt` with no prompt object, and that is not an event (P-25):
    // the window must not be told a handoff arrived with no URL. Waiting for the answer to land is
    // what makes the assertion about the queue and not about timing.
    client.popPrompt();
    QTRY_VERIFY_WITH_TIMEOUT(!client.promptInFlight(), 2000);
    QCOMPARE(promptSpy.count(), 0);

    client.popPrompt();
    QTRY_COMPARE_WITH_TIMEOUT(promptSpy.count(), 1, 2000);
    const DownloadPrompt prompt = qvariant_cast<DownloadPrompt>(promptSpy.at(0).at(0));
    QVERIFY(prompt.isValid());
    QCOMPARE(prompt.url, QStringLiteral("https://example.com/browser.zip"));
    QCOMPARE(prompt.fileName, QStringLiteral("browser.zip"));
    QCOMPARE(prompt.cookies, QStringLiteral("session=abc"));
    QCOMPARE(prompt.headers.value(QStringLiteral("Referer")).toString(),
             QStringLiteral("https://example.com"));

    // ADR-0023: the window's Exit takes the daemon with it. The request has to be on the wire
    // before the window leaves, and the answer is what says it was.
    QSignalSpy stoppedSpy(&client, &HostClient::shutdownAcknowledged);
    QVERIFY(client.shutdownHost(2000));
    QCOMPARE(lastAction.value(QStringLiteral("type")).toString(), QStringLiteral("shutdown"));
    QCOMPARE(stoppedSpy.count(), 1);

    // Nothing brings the daemon back after Exit: the disconnect that follows is the expected end,
    // not a connection to re-establish. This server is still listening, so a retry would show up
    // as a second connection.
    QTRY_VERIFY_WITH_TIMEOUT(!client.isConnected(), 2000);
    QTest::qWait(1200);
    QCOMPARE(connections, 1);
    QVERIFY(!client.shutdownHost(0));

    server.close();
}

void TestAnchorQt::answersReachTheRequestThatAsked()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());
    const QString serverName =
        QStringLiteral("anchor-qt-correlation-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));

    // Holds two probes and answers them in reverse, so the first answer on the wire belongs to the
    // second question. Each dialog's answer has to come back to the dialog that asked (P-23).
    QList<QJsonObject> heldProbes;
    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }

                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();

                    if (type == QStringLiteral("probe")) {
                        heldProbes.append(request);
                        if (heldProbes.size() < 2) {
                            continue;
                        }
                        for (int i = heldProbes.size() - 1; i >= 0; --i) {
                            const QJsonObject held = heldProbes.at(i);
                            const QJsonObject heldAction =
                                held.value(QStringLiteral("action")).toObject();
                            const QString url =
                                heldAction.value(QStringLiteral("url")).toString();
                            const QString host = url.section(QLatin1Char('/'), 2, 2);

                            QJsonObject result;
                            result.insert(QStringLiteral("url"), url);
                            result.insert(QStringLiteral("final_url"), url);
                            result.insert(QStringLiteral("file_name"),
                                          QStringLiteral("from-") + host
                                              + QStringLiteral(".bin"));
                            result.insert(QStringLiteral("total_len"), 1);
                            result.insert(QStringLiteral("ranges_honoured"), false);
                            result.insert(QStringLiteral("content_type"),
                                          QStringLiteral("application/octet-stream"));
                            result.insert(QStringLiteral("error"), QJsonValue::Null);

                            QJsonObject answer = requestWithId(held);
                            answer.insert(QStringLiteral("type"),
                                          QStringLiteral("probe_result"));
                            answer.insert(QStringLiteral("result"), result);
                            socket->write(QJsonDocument(answer).toJson(QJsonDocument::Compact)
                                          + '\n');
                        }
                        heldProbes.clear();
                        continue;
                    }

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("list_jobs")) {
                        response.insert(QStringLiteral("jobs"), QJsonArray());
                    }
                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact) + '\n');
                }
            });
        }
    });

    HostClient client;
    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);

    QStringList answers;
    client.probe(QStringLiteral("https://one.example/a.bin"), {}, QString(),
                 [&](const ProbeResult &result) { answers << result.fileName; });
    client.probe(QStringLiteral("https://two.example/b.bin"), {}, QString(),
                 [&](const ProbeResult &result) { answers << result.fileName; });

    QTRY_COMPARE_WITH_TIMEOUT(answers.size(), 2, 2000);
    // The server answered the second first; each probe still got its own answer.
    QCOMPARE(answers.at(0), QStringLiteral("from-two.example.bin"));
    QCOMPARE(answers.at(1), QStringLiteral("from-one.example.bin"));

    server.close();
}

void TestAnchorQt::theChangeFeedPushesJobsAndPrompts()
{
    qRegisterMetaType<DownloadPrompt>();

    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());

    const QString serverName =
        QStringLiteral("anchor-qt-feed-test-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));
    QLocalSocket *hostSide = nullptr;
    bool subscribed = false;
    int promptPops = 0;

    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            hostSide = socket;
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }

                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("list_jobs")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("job_list"));
                        response.insert(QStringLiteral("jobs"), QJsonArray());
                    } else if (type == QStringLiteral("subscribe")) {
                        subscribed = true;
                        response.insert(QStringLiteral("type"), QStringLiteral("empty"));
                    } else if (type == QStringLiteral("pop_prompt")) {
                        ++promptPops;
                        response.insert(QStringLiteral("type"), QStringLiteral("prompt"));
                        if (promptPops == 1) {
                            QJsonObject prompt;
                            prompt.insert(QStringLiteral("id"), QStringLiteral("prompt-1"));
                            prompt.insert(QStringLiteral("url"),
                                          QStringLiteral("https://example.com/browser.zip"));
                            prompt.insert(QStringLiteral("file_name"),
                                          QStringLiteral("browser.zip"));
                            response.insert(QStringLiteral("prompt"), prompt);
                        } else {
                            // The drain's next pop: the queue is empty (P-23).
                            response.insert(QStringLiteral("prompt"), QJsonValue::Null);
                        }
                    } else {
                        response.insert(QStringLiteral("type"), QStringLiteral("empty"));
                    }

                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact) + '\n');
                }
            });
        }
    });

    HostClient client;
    JobTableModel model;
    QObject::connect(&client, &HostClient::jobsUpdated, &model, &JobTableModel::setJobs);
    // The window's own wiring (MainWindow::onPromptAvailable, without the dialog gate): a nudge
    // is answered by pulling the prompt.
    QObject::connect(&client, &HostClient::promptAvailable, &client, &HostClient::popPrompt);
    QSignalSpy promptSpy(&client, &HostClient::promptReceived);

    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);
    QTRY_VERIFY_WITH_TIMEOUT(subscribed, 3000);

    // A frame with no request behind it is what the window paints from: the same whole list
    // `list_jobs` answers with, pushed instead of asked for (docs/protocol.md 2.15).
    QJsonObject job;
    job.insert(QStringLiteral("id"), QStringLiteral("job-1"));
    job.insert(QStringLiteral("file_name"), QStringLiteral("file.zip"));
    job.insert(QStringLiteral("state"), QStringLiteral("Downloading"));
    job.insert(QStringLiteral("downloaded"), 256);
    job.insert(QStringLiteral("total"), 1024);
    job.insert(QStringLiteral("created_at"), 1000);
    QJsonArray jobs;
    jobs.append(job);
    QJsonObject frame;
    frame.insert(QStringLiteral("v"), 1);
    frame.insert(QStringLiteral("event"), QStringLiteral("jobs_changed"));
    frame.insert(QStringLiteral("jobs"), jobs);
    hostSide->write(QJsonDocument(frame).toJson(QJsonDocument::Compact) + '\n');

    QTRY_COMPARE_WITH_TIMEOUT(model.rowCount(), 1, 2000);
    QCOMPARE(model.jobAt(0)->id, QStringLiteral("job-1"));
    QCOMPARE(model.jobAt(0)->fileName, QStringLiteral("file.zip"));

    // The nudge carries nothing: the prompt itself is still pulled, so cookies never ride a
    // frame (docs/protocol.md 2.15).
    QJsonObject nudge;
    nudge.insert(QStringLiteral("v"), 1);
    nudge.insert(QStringLiteral("event"), QStringLiteral("prompt_available"));
    hostSide->write(QJsonDocument(nudge).toJson(QJsonDocument::Compact) + '\n');

    QTRY_COMPARE_WITH_TIMEOUT(promptSpy.count(), 1, 2000);
    // One nudge can cover a burst, so the client pulls until the queue answers empty; one real pop
    // is what this asserts, the drain's empty answer is expected (P-23).
    QTRY_VERIFY_WITH_TIMEOUT(promptPops >= 1, 2000);
    const auto received = promptSpy.at(0).at(0).value<DownloadPrompt>();
    QCOMPARE(received.id, QStringLiteral("prompt-1"));
    QCOMPARE(received.fileName, QStringLiteral("browser.zip"));

    server.close();
}

void TestAnchorQt::anOlderHostWithoutTheFeedFallsBackToPolling()
{
    // A mismatched pair — a new window against a host built before the feed — must still move.
    // The subscribe is refused, the old 300 ms `list_jobs` heartbeat takes over, and the window
    // behaves exactly as it did before the feed existed.
    QTemporaryDir directory;
    QVERIFY(directory.isValid());

    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());

    const QString serverName =
        QStringLiteral("anchor-qt-oldhost-test-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));
    int listJobsSeen = 0;

    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }

                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("list_jobs")) {
                        ++listJobsSeen;
                        response.insert(QStringLiteral("type"), QStringLiteral("job_list"));
                        response.insert(QStringLiteral("jobs"), QJsonArray());
                    } else if (type == QStringLiteral("subscribe")) {
                        response.insert(QStringLiteral("status"), QStringLiteral("error"));
                        response.insert(QStringLiteral("error"),
                                        QStringLiteral("invalid request: unknown action"));
                    } else {
                        response.insert(QStringLiteral("type"), QStringLiteral("empty"));
                    }

                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact) + '\n');
                }
            });
        }
    });

    HostClient client;
    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);

    // The first paint plus the heartbeat: a refused `subscribe` restarts the 300 ms poll.
    QTRY_VERIFY_WITH_TIMEOUT(listJobsSeen >= 3, 3000);

    server.close();
}

void TestAnchorQt::refreshJobCarriesTheNewAddressAndOnlyWhatWasGiven()
{
    QTemporaryDir directory;
    QVERIFY(directory.isValid());
    {
        QFile token(directory.filePath(QStringLiteral("auth_token")));
        QVERIFY(token.open(QIODevice::WriteOnly | QIODevice::Text));
        token.write("test-token");
    }

    EnvGuard dataGuard("ANCHOR_DATA_DIR");
    EnvGuard ipcGuard("ANCHOR_IPC");
    EnvGuard hostGuard("ANCHOR_HOST_EXE");
    qputenv("ANCHOR_DATA_DIR", directory.path().toUtf8());
    qputenv("ANCHOR_HOST_EXE", directory.filePath(QStringLiteral("missing-host.exe")).toUtf8());
    const QString serverName =
        QStringLiteral("anchor-qt-refresh-%1").arg(QCoreApplication::applicationPid());
    qputenv("ANCHOR_IPC", serverName.toUtf8());

    QLocalServer server;
    QVERIFY(server.listen(serverName));

    QList<QJsonObject> refreshActions;
    QList<QJsonObject> addActions;
    QObject::connect(&server, &QLocalServer::newConnection, &server, [&] {
        while (QLocalSocket *socket = server.nextPendingConnection()) {
            auto buffer = QSharedPointer<QByteArray>::create();
            QObject::connect(socket, &QLocalSocket::readyRead, socket, [&, buffer, socket] {
                buffer->append(socket->readAll());
                for (;;) {
                    const qsizetype newline = buffer->indexOf('\n');
                    if (newline < 0) {
                        break;
                    }
                    const QByteArray line = buffer->left(newline).trimmed();
                    buffer->remove(0, newline + 1);
                    if (line.isEmpty()) {
                        continue;
                    }
                    const QJsonObject request = QJsonDocument::fromJson(line).object();
                    const QJsonObject action = request.value(QStringLiteral("action")).toObject();
                    const QString type = action.value(QStringLiteral("type")).toString();

                    QJsonObject response = requestWithId(request);
                    if (type == QStringLiteral("hello")) {
                        response.insert(QStringLiteral("type"), QStringLiteral("hello"));
                    } else if (type == QStringLiteral("list_jobs")) {
                        response.insert(QStringLiteral("jobs"), QJsonArray());
                    } else if (type == QStringLiteral("refresh_job")) {
                        refreshActions.append(action);
                        if (action.value(QStringLiteral("job_id")).toString()
                            == QStringLiteral("rejected")) {
                            response.insert(QStringLiteral("status"), QStringLiteral("error"));
                            response.insert(QStringLiteral("error"),
                                            QStringLiteral("refresh rejected: size mismatch"));
                        }
                    } else if (type == QStringLiteral("add_job")) {
                        addActions.append(action);
                        response.insert(QStringLiteral("job_id"), QStringLiteral("job-9"));
                    }
                    socket->write(QJsonDocument(response).toJson(QJsonDocument::Compact) + '\n');
                }
            });
        }
    });

    HostClient client;
    client.start();
    QTRY_VERIFY_WITH_TIMEOUT(client.isConnected(), 3000);

    // A manual paste names only the address: no headers and no cookies on the wire, so the host
    // keeps the ones the download already has.
    QString answeredId;
    QString answeredError = QStringLiteral("unset");
    client.refreshJob(QStringLiteral("job-1"), QStringLiteral("https://new.example/a.bin"), {},
                      QString(), [&](const QString &id, const QString &error) {
                          answeredId = id;
                          answeredError = error;
                      });
    QTRY_COMPARE_WITH_TIMEOUT(refreshActions.size(), 1, 2000);
    QTRY_VERIFY_WITH_TIMEOUT(answeredError.isEmpty(), 2000);
    QCOMPARE(answeredId, QStringLiteral("job-1"));
    const QJsonObject bare = refreshActions.at(0);
    QCOMPARE(bare.value(QStringLiteral("new_url")).toString(),
             QStringLiteral("https://new.example/a.bin"));
    QVERIFY(!bare.contains(QStringLiteral("headers")));
    QVERIFY(!bare.contains(QStringLiteral("cookies")));

    // A browser handoff brings the fresh session with it.
    QJsonObject headers;
    headers.insert(QStringLiteral("User-Agent"), QStringLiteral("test-agent"));
    client.refreshJob(QStringLiteral("job-2"), QStringLiteral("https://new.example/b.bin"),
                      headers, QStringLiteral(" session=xyz "), {});
    QTRY_COMPARE_WITH_TIMEOUT(refreshActions.size(), 2, 2000);
    const QJsonObject full = refreshActions.at(1);
    QCOMPARE(full.value(QStringLiteral("headers")).toObject(), headers);
    QCOMPARE(full.value(QStringLiteral("cookies")).toString(), QStringLiteral("session=xyz"));

    // The host's refusal reaches the caller in the host's words.
    QString refusal;
    client.refreshJob(QStringLiteral("rejected"), QStringLiteral("https://new.example/c.bin"), {},
                      QString(), [&](const QString &, const QString &error) { refusal = error; });
    QTRY_COMPARE_WITH_TIMEOUT(refusal, QStringLiteral("refresh rejected: size mismatch"), 2000);

    // A browser capture's page travels with the add, so the row can reopen it later.
    AddRequest request;
    request.url = QStringLiteral("https://cdn.example.com/file.iso");
    request.destDir = QStringLiteral("C:/downloads");
    request.fileName = QStringLiteral("file.iso");
    request.originPage = QStringLiteral("https://github.com/org/repo/releases/tag/v1");
    client.addJob(request, {});
    QTRY_COMPARE_WITH_TIMEOUT(addActions.size(), 1, 2000);
    QCOMPARE(addActions.at(0).value(QStringLiteral("origin_page")).toString(),
             request.originPage);

    // A typed URL has no page, and nothing is sent for it.
    AddRequest typed;
    typed.url = QStringLiteral("https://cdn.example.com/typed.iso");
    typed.destDir = QStringLiteral("C:/downloads");
    typed.fileName = QStringLiteral("typed.iso");
    client.addJob(typed, {});
    QTRY_COMPARE_WITH_TIMEOUT(addActions.size(), 2, 2000);
    QVERIFY(!addActions.at(1).contains(QStringLiteral("origin_page")));

    server.close();
}
