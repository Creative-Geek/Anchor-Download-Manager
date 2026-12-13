#include "DownloadFileInfoDialog.h"

#include "AddDialogFrame.h"
#include "AddFlow.h"
#include "HostClient.h"
#include "Log.h"
#include "UiMetrics.h"

#include <QCheckBox>
#include <QComboBox>
#include <QDir>
#include <QFileDialog>
#include <QFileIconProvider>
#include <QFileInfo>
#include <QFrame>
#include <QGridLayout>
#include <QHBoxLayout>
#include <QIcon>
#include <QJsonObject>
#include <QLabel>
#include <QLineEdit>
#include <QLocale>
#include <QPointer>
#include <QPushButton>
#include <QSettings>
#include <QSignalBlocker>
#include <QSizePolicy>
#include <QStyle>
#include <QUrl>
#include <QVBoxLayout>

#include <utility>

namespace {

QString urlFileName(const QString &url)
{
    const QUrl parsed(url);
    return QUrl::fromPercentEncoding(parsed.fileName().toUtf8());
}

QString formatSize(std::optional<qint64> bytes)
{
    if (!bytes || *bytes < 0) {
        return QStringLiteral("(unknown)");
    }
    return QLocale().formattedDataSize(*bytes);
}

} // namespace

DownloadFileInfoDialog::DownloadFileInfoDialog(
    HostClient *client, const QString &url, const QJsonObject &headers, const QString &cookies,
    const QString &prefillFileName, const QString &prefillDestDir, const QJsonObject &hostSettings,
    std::function<std::optional<qint64>(const QString &jobId)> remainingBytesForJob,
    std::function<bool(const QString &destDir, const QString &fileName,
                       const QString &excludeJobId)>
        hasOurEntryForTarget,
    const QString &originPage, bool fromBrowser, const QString &finalUrl,
    std::optional<qint64> prefillSize, const QString &preResolvedPolicy,
    const QString &displayUrl, QWidget *parent, const QStringList &segmentUrls,
    const QList<double> &segmentDurations, std::optional<QString> postData,
    std::optional<QString> postContentType, std::optional<QString> priorPostData,
    std::optional<QString> priorPostContentType)
    : QDialog(parent)
    , m_client(client)
    , m_remainingBytesForJob(std::move(remainingBytesForJob))
    , m_hasOurEntryForTarget(std::move(hasOurEntryForTarget))
    , m_url(url)
    , m_headers(headers)
    , m_cookies(cookies)
    , m_originPage(originPage)
    , m_fromBrowser(fromBrowser)
    , m_finalUrl(finalUrl)
    , m_segmentUrls(segmentUrls)
    , m_segmentDurations(segmentDurations)
    , m_postData(std::move(postData))
    , m_postContentType(std::move(postContentType))
    , m_priorPostData(std::move(priorPostData))
    , m_priorPostContentType(std::move(priorPostContentType))
    , m_hostSettings(hostSettings)
    , m_preResolvedPolicy(preResolvedPolicy)
{
    // Unowned Add dialog frame: own taskbar button, minimize box, no maximize box, and the
    // always-on-top band — it floats above every other program's window, the browser included,
    // until it is minimized or closed. Those flags only apply to a window Windows does not treat
    // as owned, which is why the caller creates this dialog without a parent.
    setWindowFlags(AddDialogFrame::windowFlags(true));
    // A window of its own can be the only window on screen — the main window is in the tray, or is
    // closed to it — and closing this dialog, or the last of several, must never quit the app. The
    // app exits through File -> Exit or the tray, closing open Add dialogs cleanly.
    setAttribute(Qt::WA_QuitOnClose, false);
    setWindowTitle(tr("Download File Info"));
    setModal(true);
    setSizeGripEnabled(false);

    // Client area measures 572 px wide. The field
    // column is centred in the window; the icon/size panel sits in the right margin, and the URL
    // and Description fields stop at the form edge instead of running under it.
    auto *layout = new QVBoxLayout(this);
    layout->setContentsMargins(0, 10, 0, 11);
    layout->setSpacing(8);

    auto *grid = new QGridLayout;
    grid->setContentsMargins(28, 0, 20, 0);
    grid->setHorizontalSpacing(8);
    grid->setVerticalSpacing(7);
    grid->setColumnMinimumWidth(0, 72);
    grid->setColumnMinimumWidth(1, 356);
    grid->setColumnMinimumWidth(2, 8);
    grid->setColumnMinimumWidth(3, 64);

    auto *urlLabel = new QLabel(tr("URL"), this);
    // Show the address the transfer uses (the redirect target when followed). Both addresses are
    // kept on the job: duplicate lookup keys on the transfer address, the original stays for the
    // refresh/fallback path (ADR-0145).
    m_urlEdit = new QLineEdit(displayUrl.isEmpty() ? url : displayUrl, this);
    m_urlEdit->setReadOnly(true);
    m_urlEdit->setCursorPosition(0);
    UiMetrics::pinHeight(m_urlEdit, 23);
    grid->addWidget(urlLabel, 0, 0, Qt::AlignRight | Qt::AlignVCenter);
    grid->addWidget(m_urlEdit, 0, 1);

    auto *categoryLabel = new QLabel(tr("Category"), this);
    m_category = new QComboBox(this);
    m_category->addItems({tr("Compressed"), tr("Documents"), tr("Music"), tr("Programs"),
                          tr("Video"), tr("General")});
    m_category->setFixedWidth(180);
    UiMetrics::pinHeight(m_category, 24);
    auto *categoryRow = new QHBoxLayout;
    categoryRow->setContentsMargins(0, 0, 0, 0);
    categoryRow->addWidget(m_category);
    categoryRow->addStretch(1);
    grid->addWidget(categoryLabel, 1, 0, Qt::AlignRight | Qt::AlignVCenter);
    grid->addLayout(categoryRow, 1, 1);

    auto *saveAsLabel = new QLabel(tr("Save As"), this);
    auto *saveRow = new QHBoxLayout;
    saveRow->setContentsMargins(0, 0, 0, 0);
    saveRow->setSpacing(6);
    m_saveAs = new QLineEdit(this);
    UiMetrics::pinHeight(m_saveAs, 22);
    m_browseButton = new QPushButton(QStringLiteral("\u2026"), this);
    UiMetrics::pinSize(m_browseButton, QSize(28, 22));
    m_browseButton->setAutoDefault(false);
    m_browseButton->setToolTip(tr("Browse..."));
    m_browseButton->setAccessibleName(tr("Browse..."));
    saveRow->addWidget(m_saveAs, 1);
    saveRow->addWidget(m_browseButton);
    grid->addWidget(saveAsLabel, 2, 0, Qt::AlignRight | Qt::AlignVCenter);
    grid->addLayout(saveRow, 2, 1);

    m_rememberPath = new QCheckBox(this);
    m_rememberPath->setSizePolicy(QSizePolicy::Maximum, QSizePolicy::Fixed);
    UiMetrics::pinHeight(m_rememberPath, 20);
    auto *rememberRule = new QFrame(this);
    rememberRule->setFrameShape(QFrame::HLine);
    rememberRule->setFrameShadow(QFrame::Sunken);
    rememberRule->setFixedHeight(2);
    rememberRule->setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    auto *rememberRow = new QHBoxLayout;
    rememberRow->setContentsMargins(0, 0, 0, 0);
    rememberRow->setSpacing(8);
    rememberRow->addWidget(m_rememberPath);
    rememberRow->addWidget(rememberRule, 1, Qt::AlignVCenter);

    // The folder the box would remember, shown for every category. It is display-only until the
    // host stores per-category roots (P-19), so it is read-only and follows the category's path.
    m_rememberPathEdit = new QLineEdit(this);
    m_rememberPathEdit->setReadOnly(true);
    m_rememberPathEdit->setFocusPolicy(Qt::NoFocus);
    UiMetrics::pinHeight(m_rememberPathEdit, 22);
    auto *rememberBlock = new QVBoxLayout;
    rememberBlock->setContentsMargins(0, 0, 0, 0);
    rememberBlock->setSpacing(3);
    rememberBlock->addLayout(rememberRow);
    rememberBlock->addWidget(m_rememberPathEdit);
    grid->addLayout(rememberBlock, 3, 1);

    auto *descriptionLabel = new QLabel(tr("Description"), this);
    m_description = new QLineEdit(this);
    m_description->setMaxLength(255);
    UiMetrics::pinHeight(m_description, 22);
    grid->addWidget(descriptionLabel, 4, 0, Qt::AlignRight | Qt::AlignVCenter);
    grid->addWidget(m_description, 4, 1);

    auto *panel = new QVBoxLayout;
    // Sits in the right margin, down and in a little from the corner, with a smaller icon.
    panel->setContentsMargins(0, 32, 0, 0);
    panel->setSpacing(6);
    m_fileIcon = new QLabel(this);
    m_fileIcon->setAlignment(Qt::AlignCenter);
    m_fileIcon->setFixedSize(32, 32);
    m_sizeLabel = new QLabel(tr("(unknown)"), this);
    m_sizeLabel->setAlignment(Qt::AlignCenter);
    m_sizeLabel->setMinimumWidth(64);
    panel->addWidget(m_fileIcon, 0, Qt::AlignHCenter);
    panel->addWidget(m_sizeLabel, 0, Qt::AlignHCenter);
    panel->addStretch(1);
    grid->addLayout(panel, 0, 3, 4, 1, Qt::AlignTop);

    // The button row lives in the same field column, so it cannot drift from the fields' width:
    // three equal buttons with equal gaps divide the 356 px column exactly.
    auto *buttonRow = new QHBoxLayout;
    buttonRow->setContentsMargins(0, 0, 0, 0);
    buttonRow->setSpacing(10);
    m_laterButton = new QPushButton(tr("Download &Later"), this);
    m_startButton = new QPushButton(tr("&Start Download"), this);
    m_startButton->setDefault(true);
    m_startButton->setAutoDefault(true);
    m_cancelButton = new QPushButton(tr("Cancel"), this);
    m_laterButton->setAutoDefault(false);
    m_cancelButton->setAutoDefault(false);
    for (QPushButton *button : {m_laterButton, m_startButton, m_cancelButton}) {
        UiMetrics::pinHeight(button, 24);
        button->setSizePolicy(QSizePolicy::Expanding, QSizePolicy::Fixed);
    }
    buttonRow->addWidget(m_laterButton, 1);
    buttonRow->addWidget(m_startButton, 1);
    buttonRow->addWidget(m_cancelButton, 1);
    grid->addLayout(buttonRow, 5, 1);

    layout->addLayout(grid);

    QSettings settings;
    m_rememberGeneralChecked =
        settings.value(QStringLiteral("add/rememberGeneralPath"), true).toBool();

    QString initialName = prefillFileName;
    if (initialName.isEmpty()) {
        initialName = urlFileName(url);
    }
    const int initialCategory =
        static_cast<int>(AddFlow::categoryForFileName(initialName));
    m_category->setCurrentIndex(initialCategory);
    m_fileName = initialName;
    m_fileNameEdited = !prefillFileName.isEmpty();
    if (!prefillDestDir.isEmpty()) {
        m_destDir = QDir::cleanPath(prefillDestDir);
        m_destDirEdited = true;
    } else {
        m_destDir = categoryDir(initialCategory);
    }
    updateSaveAsText();

    connect(m_browseButton, &QPushButton::clicked, this, &DownloadFileInfoDialog::browse);
    connect(m_startButton, &QPushButton::clicked, this,
            &DownloadFileInfoDialog::startDownload);
    connect(m_laterButton, &QPushButton::clicked, this,
            &DownloadFileInfoDialog::downloadLater);
    connect(m_cancelButton, &QPushButton::clicked, this, &QDialog::reject);
    connect(m_rememberPath, &QCheckBox::toggled, this, [this](bool checked) {
        if (m_category->currentIndex() == static_cast<int>(AddFlow::Category::General)) {
            m_rememberGeneralChecked = checked;
        }
    });
    connect(m_category, &QComboBox::currentIndexChanged, this, [this](int index) {
        updateRememberState();
        if (!m_destDirEdited) {
            setDestDir(categoryDir(index));
        }
    });
    connect(m_saveAs, &QLineEdit::textEdited, this, [this](const QString &text) {
        const QString native = QDir::fromNativeSeparators(text);
        const QFileInfo info(native);
        m_fileName = info.fileName();
        m_destDir = info.absolutePath();
        m_fileNameEdited = true;
        m_destDirEdited = true;
        // Do not call updateSaveAsText here: rewriting the field while it is being edited would
        // move the caret. The icon and Remember folder still follow it.
        updateFilePanel();
        updateRememberState();
    });

    if (prefillSize) {
        // The browser already saw the length, so display it immediately without asking the server
        // again.
        setProbedSize(prefillSize);
    }

    if (!m_client->isConnected()) {
        setStatus(tr("The host is not connected; download details are unknown."), true);
    } else {
        m_startImmediately =
            m_hostSettings.value(QStringLiteral("start_immediately")).toBool(true);
        if (m_startImmediately) {
            // When starting immediately is enabled, the download begins the moment this dialog
            // appears, in the folder it is showing, and its first request is the transfer itself.
            //
            // Any name collision already on disk is resolved before drawing by numbering to `_2`
            // in Save As silently. That only runs early here when the dialog already knows the
            // real name (a browser handoff) and no earlier choice named it; every other path runs
            // the same check when Start asks.
            if (!m_fromBrowser || !m_preResolvedPolicy.isEmpty() || m_fileName.isEmpty()) {
                createProvisionalJob();
            } else {
                setStatus(tr("Checking the destination..."));
                QPointer<DownloadFileInfoDialog> self(this);
                m_client->checkTarget(m_destDir, m_fileName,
                                      [self](const TargetCheck &check, const QString &error) {
                                          // Start or Cancel may have been clicked while the
                                          // check was in flight: the dialog already decided.
                                          if (!self || self->m_rejected || self->m_submitting
                                              || !self->m_provisionalJobId.isEmpty()) {
                                              return;
                                          }
                                          if (!error.isEmpty()) {
                                              qWarning().noquote()
                                                  << "the target check before the add failed:"
                                                  << error;
                                              self->setStatus(tr("Ready."));
                                              self->createProvisionalJob();
                                              return;
                                          }
                                          self->onOpeningTargetChecked(check);
                                      });
            }
        } else if (!m_fromBrowser) {
            // A typed URL with immediate start off probes first: no handoff metadata exists, and
            // the probe is the only way to name the file before Start.
            m_probing = true;
            setStatus(tr("Probing the server..."));
            // The answer comes back to this dialog, not to whoever listens first (P-23). That is
            // what lets several add dialogs be open at once with different URLs.
            QPointer<DownloadFileInfoDialog> self(this);
            m_client->probe(
                m_url, m_headers, m_cookies,
                [self](const ProbeResult &result) {
                    if (self) {
                        self->onProbeFinished(result);
                    }
                },
                m_postData, m_postContentType);
        } else {
            // A browser capture with immediate start off sends nothing until Start: the handoff's
            // own metadata already names the file.
            setStatus(tr("Ready."));
        }
    }

    // Fixed 572x216 client window with no resize grip, sized so the layout fits cleanly. macOS
    // keeps its own control metrics, so there the width stays and the height follows the content.
    if (UiMetrics::useNativeMetrics) {
        UiMetrics::sizeToContent(this, layout, 572);
    } else {
        layout->activate();
        setFixedSize(572, 216);
    }

    // The debug log follows one handoff from the browser, or one Add URL, all the way to the job.
    qInfo().noquote() << "add dialog opened for" << Log::redactUrl(m_url)
                      << (m_client->isConnected() ? "(probing)" : "(host not connected)");
}

void DownloadFileInfoDialog::browse()
{
    const QString chosen = QFileDialog::getSaveFileName(
        this, tr("Save As"), m_saveAs->text(), QString(), nullptr,
        QFileDialog::DontConfirmOverwrite);
    if (chosen.isEmpty()) {
        return;
    }

    const QFileInfo info(QDir::fromNativeSeparators(chosen));
    m_destDir = info.absolutePath();
    m_fileName = info.fileName();
    m_destDirEdited = true;
    m_fileNameEdited = true;
    updateSaveAsText();
}

void DownloadFileInfoDialog::setSubmitting(bool submitting)
{
    m_submitting = submitting;
    m_browseButton->setEnabled(!submitting);
    m_startButton->setEnabled(!submitting);
    m_laterButton->setEnabled(!submitting);
    m_cancelButton->setEnabled(!submitting);
    m_category->setEnabled(!submitting);
    m_saveAs->setEnabled(!submitting);
    m_description->setEnabled(!submitting);
    updateRememberState();
}

void DownloadFileInfoDialog::setStatus(const QString &text, bool error)
{
    // The File Info dialog has no visible status line: keep `(unknown)` while a probe is
    // outstanding and surface a failed Start in a message box. Keep the text in the log for
    // diagnosis.
    if (error) {
        qWarning().noquote() << "add dialog:" << text;
    } else {
        qInfo().noquote() << "add dialog:" << text;
    }
}

void DownloadFileInfoDialog::setFileName(const QString &fileName)
{
    m_fileName = fileName;
    updateSaveAsText();
}

void DownloadFileInfoDialog::setDestDir(const QString &destDir)
{
    m_destDir = QDir::cleanPath(destDir);
    updateSaveAsText();
}

void DownloadFileInfoDialog::updateSaveAsText()
{
    QString path;
    if (m_destDir.isEmpty()) {
        path = m_fileName;
    } else if (m_fileName.isEmpty()) {
        path = m_destDir + QDir::separator();
    } else {
        path = QDir(m_destDir).filePath(m_fileName);
    }
    m_saveAs->setText(QDir::toNativeSeparators(path));

    updateFilePanel();
    updateRememberState();
}

void DownloadFileInfoDialog::updateFilePanel()
{
    const QString target = m_destDir.isEmpty()
        ? m_fileName
        : QDir(m_destDir).filePath(m_fileName);
    QIcon icon = QFileIconProvider().icon(QFileInfo(target));
    if (icon.isNull()) {
        icon = style()->standardIcon(QStyle::SP_FileIcon);
    }
    m_fileIcon->setPixmap(icon.pixmap(40, 40));

    m_sizeLabel->setText(formatSize(m_probedSize));
    if (m_probedSize && *m_probedSize >= 0) {
        m_sizeLabel->setToolTip(tr("%1 bytes").arg(QLocale().toString(*m_probedSize)));
    } else {
        m_sizeLabel->setToolTip(QString());
    }
}

void DownloadFileInfoDialog::setProbedSize(std::optional<qint64> bytes)
{
    m_probedSize = bytes;
    updateFilePanel();
}

void DownloadFileInfoDialog::applyLiveSize(std::optional<qint64> bytes)
{
    // ADR-0033: the first transfer response can correct a stale handoff hint (the gzip length).
    // The dialog follows the job's total even when it differs from the browser's prefill.
    const std::optional<qint64> next = AddFlow::sizeAfterLiveUpdate(m_probedSize, bytes);
    if (next != m_probedSize) {
        setProbedSize(next);
    }
}

void DownloadFileInfoDialog::updateRememberState()
{
    const auto category = static_cast<AddFlow::Category>(m_category->currentIndex());
    const bool enabled = AddFlow::rememberPathEnabled(category);

    m_rememberPath->setText(AddFlow::rememberPathLabel(m_category->currentText()));
    {
        // The box has one state that can be stored today: General's. Switching to a category
        // without storage unchecks the disabled box, and coming back restores the General choice.
        const QSignalBlocker blocker(m_rememberPath);
        m_rememberPath->setChecked(enabled ? m_rememberGeneralChecked : false);
    }
    m_rememberPath->setEnabled(enabled && !m_submitting);
    m_rememberPath->setToolTip(enabled
                                   ? QString()
                                   : tr("Per-category folders come later."));

    QString folder = enabled ? m_destDir : categoryDir(m_category->currentIndex());
    if (!folder.isEmpty() && !folder.endsWith(QDir::separator())) {
        folder += QDir::separator();
    }
    m_rememberPathEdit->setText(QDir::toNativeSeparators(folder));
    m_rememberPathEdit->setToolTip(enabled ? tr("The folder this add will remember.")
                                           : tr("Per-category folders come later."));
    m_rememberPathEdit->setEnabled(enabled && !m_submitting);
}

QString DownloadFileInfoDialog::baseDownloadDir() const
{
    return AddFlow::baseDownloadDir(
        m_hostSettings.value(QStringLiteral("default_download_dir")).toString());
}

QString DownloadFileInfoDialog::categoryDir(int index) const
{
    return AddFlow::categoryDir(baseDownloadDir(), static_cast<AddFlow::Category>(index));
}

void DownloadFileInfoDialog::rememberGeneralPathOnHost()
{
    // "Remember this path" updates the single default download directory on the host so the File
    // Info dialog, Options dialog, and browser handoffs all use one folder. The rule and its guards
    // live in AddFlow under unit-test coverage; an empty object means the box is unticked, or
    // the host's settings reply is not complete enough to rewrite safely.
    const QJsonObject update = AddFlow::rememberedPathUpdate(m_hostSettings, m_destDir,
                                                             m_rememberPath->isChecked());
    if (!update.isEmpty()) {
        m_client->setSettings(update);
    }
}
