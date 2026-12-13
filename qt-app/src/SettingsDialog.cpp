#include "SettingsDialog.h"

#include "AddFlow.h"
#include "HostClient.h"
#include "HostPaths.h"
#include "Log.h"
#include "Theme.h"

#include <QCheckBox>
#include <QComboBox>
#include <QDialogButtonBox>
#include <QDir>
#include <QFileDialog>
#include <QFileInfo>
#include <QFormLayout>
#include <QHBoxLayout>
#include <QLabel>
#include <QLineEdit>
#include <QProcess>
#include <QPushButton>
#include <QSettings>
#include <QSpinBox>
#include <QStandardPaths>
#include <QTabWidget>
#include <QVBoxLayout>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#endif

namespace {

// ADR-0015: the host clamps the global limit to 64 KB/s .. 1 GB/s.
constexpr int kMinKbps = 64;
constexpr int kMaxKbps = 1048576;
constexpr int kConnectionsMin = 1;
constexpr int kConnectionsMax = 32;
constexpr int kConcurrentMin = 1;
constexpr int kConcurrentMax = 16;

QString completionSuppressKey()
{
    return QStringLiteral("completedDialog/suppress");
}

} // namespace

SettingsDialog::SettingsDialog(HostClient *client, QWidget *parent, Tab initialTab)
    : QDialog(parent)
    , m_client(client)
{
    setWindowTitle(tr("Settings"));
    setModal(true);

    auto *tabs = new QTabWidget(this);
    tabs->setObjectName(QStringLiteral("settingsTabs"));

    // ---- General ------------------------------------------------------------
    auto *general = new QWidget(tabs);
    auto *generalForm = new QFormLayout(general);

    // The theme (ADR-0095): a client-side preference applied as Qt's color-scheme override, so
    // the Windows 11 style paints the chosen scheme even when the desktop says otherwise.
    m_themeCombo = new QComboBox(general);
    m_themeCombo->setObjectName(QStringLiteral("themeCombo"));
    m_themeCombo->addItem(tr("Follow the system"));
    m_themeCombo->addItem(tr("Light"));
    m_themeCombo->addItem(tr("Dark"));
    m_themeCombo->setCurrentIndex(static_cast<int>(Theme::mode()));
    generalForm->addRow(tr("Theme:"), m_themeCombo);

    m_debugCheck = new QCheckBox(tr("Debug console (takes effect on the next launch)"), general);
    m_debugCheck->setObjectName(QStringLiteral("debugCheck"));
#if defined(Q_OS_WIN)
    generalForm->addRow(QString(), m_debugCheck);
#else
    // ADR-0114: no console is opened on Linux; the log file is always kept. The hidden box still
    // carries the host's `debug_mode` through a settings save unchanged.
    m_debugCheck->hide();
#endif

    // Where the logs land, so nobody has to guess: the window keeps `anchor.log` here and the
    // host keeps its own file beside it (P-20). The files are kept for every run; the checkbox
    // only decides whether a console is opened beside them.
    auto *debugHint = new QLabel(
        tr("Logs are always kept here: %1")
            .arg(QDir::toNativeSeparators(Log::logsDir(HostPaths::dataDir()))),
        general);
    debugHint->setWordWrap(true);
    generalForm->addRow(QString(), debugHint);

    // The update check is client-local (the host does not need to know) and beta-only. It sends
    // the application version, never an id; the rollout bucket stays in this settings file.
    m_updateCheck = new QCheckBox(tr("Check for updates automatically"), general);
    m_updateCheck->setObjectName(QStringLiteral("updateCheck"));
    generalForm->addRow(QString(), m_updateCheck);
    auto *updateHint = new QLabel(
        tr("Once a day, Anchor checks a signed update note and sends only its version. No id, no "
           "telemetry."),
        general);
    updateHint->setWordWrap(true);
    generalForm->addRow(QString(), updateHint);

    generalForm->addRow(new QLabel(tr("Browser Extension Integration:"), general));
    auto *integrationHint = new QLabel(
        tr("Anchor captures downloads through the native messaging manifest it registers for "
           "Chrome, Brave and Helium."),
        general);
    integrationHint->setWordWrap(true);
    generalForm->addRow(QString(), integrationHint);
    auto *registerButton = new QPushButton(tr("Register Native Messaging Manifest"), general);
    connect(registerButton, &QPushButton::clicked, this,
            &SettingsDialog::registerNativeMessaging);
    generalForm->addRow(QString(), registerButton);
    m_integrationStatus = new QLabel(general);
    m_integrationStatus->setWordWrap(true);
    generalForm->addRow(QString(), m_integrationStatus);

    tabs->addTab(general, tr("General"));

    // ---- Downloads ----------------------------------------------------------
    // Downloads tab: default folder, immediate-start toggle, and the completion dialog stay
    // together here because all three govern what happens around a download rather than global app
    // preferences.
    // debug console and the browser registration stay on General.
    auto *downloads = new QWidget(tabs);
    auto *downloadsForm = new QFormLayout(downloads);

    m_folderEdit = new QLineEdit(downloads);
    // The host may have no default folder yet; resolve the system Downloads folder in that case,
    // and the Add dialog starts from the same call.
    m_folderEdit->setText(QDir::toNativeSeparators(AddFlow::systemDownloadDir()));
    auto *browse = new QPushButton(tr("Browse..."), downloads);
    connect(browse, &QPushButton::clicked, this, &SettingsDialog::browseForFolder);
    auto *folderRow = new QHBoxLayout;
    folderRow->addWidget(m_folderEdit, 1);
    folderRow->addWidget(browse);
    downloadsForm->addRow(tr("Default Download Folder:"), folderRow);

    // Enabled by default (`start_immediately = true`). The label was shortened in 2026-11 so it
    // does not widen the dialog unnecessarily (owner note).
    m_startImmediatelyCheck = new QCheckBox(
        tr("Start downloading while the \"File Info\" dialog is open"),
        downloads);
    downloadsForm->addRow(QString(), m_startImmediatelyCheck);

    // Toggle for the completion dialog with its per-job opt-out; it belongs with the other
    // "what happens around a download" switches on this tab, not with the app-level General ones.
    m_showCompleteCheck = new QCheckBox(tr("Show dialog when download completes"), downloads);
    downloadsForm->addRow(QString(), m_showCompleteCheck);

    tabs->addTab(downloads, tr("Downloads"));

    // ---- Connection ---------------------------------------------------------
    auto *connection = new QWidget(tabs);
    auto *connectionForm = new QFormLayout(connection);

    m_connectionsSpin = new QSpinBox(connection);
    m_connectionsSpin->setRange(kConnectionsMin, kConnectionsMax);
    m_connectionsSpin->setSuffix(tr("  connections"));
    connectionForm->addRow(tr("Default Connections Per File:"), m_connectionsSpin);

    m_concurrentSpin = new QSpinBox(connection);
    m_concurrentSpin->setRange(kConcurrentMin, kConcurrentMax);
    m_concurrentSpin->setSuffix(tr("  at once"));
    connectionForm->addRow(tr("Max Concurrent Downloads:"), m_concurrentSpin);

    m_globalLimitCheck = new QCheckBox(tr("Limit global speed"), connection);
    m_globalLimitSpin = new QSpinBox(connection);
    m_globalLimitSpin->setRange(kMinKbps, kMaxKbps);
    m_globalLimitSpin->setValue(
        static_cast<int>(SettingsDialog::kDefaultGlobalLimitBytes / 1024));
    m_globalLimitSpin->setSuffix(tr("  KB/s"));
    m_globalLimitSpin->setEnabled(false);
    connect(m_globalLimitCheck, &QCheckBox::toggled, m_globalLimitSpin, &QWidget::setEnabled);
    auto *limitRow = new QHBoxLayout;
    limitRow->addWidget(m_globalLimitCheck);
    limitRow->addWidget(m_globalLimitSpin);
    limitRow->addStretch(1);
    connectionForm->addRow(QString(), limitRow);

    tabs->addTab(connection, tr("Connection"));

    auto *buttons = new QDialogButtonBox(QDialogButtonBox::Ok | QDialogButtonBox::Cancel, this);
    connect(buttons, &QDialogButtonBox::accepted, this, [this] {
        m_client->setSettings(settingsFromUi());
        // Applies at once (ADR-0095); open windows take the palette change and repaint.
        Theme::setMode(static_cast<Theme::Mode>(m_themeCombo->currentIndex()));
        QSettings local(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
        local.setValue(completionSuppressKey(), !m_showCompleteCheck->isChecked());
        local.setValue(QStringLiteral("update/autoCheck"), m_updateCheck->isChecked());
        accept();
    });
    connect(buttons, &QDialogButtonBox::rejected, this, &QDialog::reject);

    auto *layout = new QVBoxLayout(this);
    layout->addWidget(tabs);
    layout->addWidget(buttons);

    // The chip's right click lands on Connection; an ordinary Settings open starts on General.
    tabs->setCurrentIndex(static_cast<int>(initialTab));

    // The completion-dialog toggle is client-local UI state, so it lives in QSettings rather than
    // on the host.
    const QSettings local(QStringLiteral("Anchor"), QStringLiteral("Anchor"));
    m_showCompleteCheck->setChecked(
        !local.value(completionSuppressKey(), false).toBool());
    m_updateCheck->setChecked(
        local.value(QStringLiteral("update/autoCheck"), true).toBool());

    connect(m_client, &HostClient::settingsReceived, this, &SettingsDialog::onSettingsReceived);
    m_client->getSettings();
}

void SettingsDialog::onSettingsReceived(const QJsonObject &settings)
{
    // Only fill the form once: a late reply must not overwrite what the user has typed.
    if (m_loaded) {
        return;
    }
    applyToUi(settings);
    m_loaded = true;
}

void SettingsDialog::applyToUi(const QJsonObject &settings)
{
    // A host with no default folder of its own still has to show one, so the system Downloads
    // folder stands in — the same call the Add dialog starts from (ADR-0022).
    m_folderEdit->setText(QDir::toNativeSeparators(AddFlow::baseDownloadDir(
        settings.value(QStringLiteral("default_download_dir")).toString())));

    const int connections = settings.value(QStringLiteral("max_conns_per_file")).toInt(8);
    m_connectionsSpin->setValue(qBound(kConnectionsMin, connections, kConnectionsMax));

    const int concurrent = settings.value(QStringLiteral("max_concurrent_jobs")).toInt(3);
    m_concurrentSpin->setValue(qBound(kConcurrentMin, concurrent, kConcurrentMax));

    const qint64 limit = static_cast<qint64>(
        settings.value(QStringLiteral("speed_limit_global")).toDouble(0.0));
    m_globalLimitCheck->setChecked(limit > 0);
    if (limit > 0) {
        const int kbps = static_cast<int>(limit / 1024);
        m_globalLimitSpin->setValue(qBound(kMinKbps, kbps, kMaxKbps));
    }

    m_debugCheck->setChecked(settings.value(QStringLiteral("debug_mode")).toBool(false));

    // Absent means enabled by default.
    m_startImmediatelyCheck->setChecked(
        settings.value(QStringLiteral("start_immediately")).toBool(true));
}

QJsonObject SettingsDialog::settingsFromUi() const
{
    QJsonObject settings;
    settings.insert(QStringLiteral("max_conns_per_file"), m_connectionsSpin->value());
    settings.insert(QStringLiteral("max_concurrent_jobs"), m_concurrentSpin->value());

    const QString dir = m_folderEdit->text().trimmed();
    settings.insert(QStringLiteral("default_download_dir"),
                    dir.isEmpty() ? QJsonValue(QJsonValue::Null) : QJsonValue(dir));

    const qint64 limit = m_globalLimitCheck->isChecked()
        ? static_cast<qint64>(m_globalLimitSpin->value()) * 1024
        : 0;
    settings.insert(QStringLiteral("speed_limit_global"), static_cast<double>(limit));

    settings.insert(QStringLiteral("debug_mode"), m_debugCheck->isChecked());
    settings.insert(QStringLiteral("start_immediately"), m_startImmediatelyCheck->isChecked());
    return settings;
}

void SettingsDialog::browseForFolder()
{
    const QString start = m_folderEdit->text().trimmed();
    const QString folder = QFileDialog::getExistingDirectory(
        this, tr("Select the default download folder"),
        start.isEmpty() ? QDir::homePath() : start);
    if (!folder.isEmpty()) {
        m_folderEdit->setText(QDir::toNativeSeparators(folder));
    }
}

void SettingsDialog::registerNativeMessaging()
{
    const QString executable = HostPaths::hostExecutable();
    if (!QFileInfo::exists(executable)) {
        m_integrationStatus->setText(
            tr("anchor-host was not found at %1.").arg(QDir::toNativeSeparators(executable)));
        return;
    }

    QProcess process;
    process.setProgram(executable);
    process.setArguments({QStringLiteral("--register-nm")});
#if defined(Q_OS_WIN)
    process.setCreateProcessArgumentsModifier([](QProcess::CreateProcessArguments *arguments) {
        arguments->flags |= CREATE_NO_WINDOW;
    });
#endif
    m_integrationStatus->setText(tr("Registering..."));
    process.start();
    if (!process.waitForFinished(15000)) {
        process.kill();
        process.waitForFinished(2000);
        m_integrationStatus->setText(tr("Registration timed out."));
        return;
    }

    const QString output = QString::fromLocal8Bit(process.readAllStandardOutput()).trimmed();
    const QString error = QString::fromLocal8Bit(process.readAllStandardError()).trimmed();
    if (process.exitCode() != 0) {
        m_integrationStatus->setText(
            error.isEmpty() ? tr("Registration failed.") : error);
        return;
    }
    m_integrationStatus->setText(output.isEmpty() ? tr("Manifest registered.") : output);
}
