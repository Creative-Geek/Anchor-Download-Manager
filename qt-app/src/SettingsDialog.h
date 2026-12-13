#pragma once

#include <QDialog>
#include <QJsonObject>

class HostClient;
class QCheckBox;
class QComboBox;
class QLabel;
class QLineEdit;
class QPushButton;
class QSpinBox;
class QTabWidget;

/// The Settings window's scope: General (the theme, the debug console on Windows, and the
/// browser integration), Downloads (the default folder, "Start downloading immediately while
/// displaying Download File Info dialog", the completion dialog), and Connection (connections per
/// file, concurrent downloads, the global speed limit).
///
/// The values themselves are the host's (`get_settings` / `set_settings`, ADR-0013); the client
/// keeps no preferences file beyond the completion-dialog choice and the theme, both of which are
/// the window's own. Changes are applied on OK.
class SettingsDialog : public QDialog {
    Q_OBJECT
public:
    /// The tab the window opens on. The status-bar speed-limit chip's right click asks for
    /// Connection; everything else starts on General.
    enum class Tab { General = 0, Downloads = 1, Connection = 2 };

    /// First-on value for the status-bar chip, matching this window's spin-box default: 2048 KB/s.
    static constexpr qint64 kDefaultGlobalLimitBytes = 2048 * 1024;

    SettingsDialog(HostClient *client, QWidget *parent = nullptr, Tab initialTab = Tab::General);

private slots:
    void onSettingsReceived(const QJsonObject &settings);
    void browseForFolder();
    void registerNativeMessaging();

private:
    void applyToUi(const QJsonObject &settings);
    QJsonObject settingsFromUi() const;

    HostClient *m_client;
    bool m_loaded = false;

    QTabWidget *m_tabs = nullptr;

    QLineEdit *m_folderEdit = nullptr;
    QComboBox *m_themeCombo = nullptr;
    QCheckBox *m_showCompleteCheck = nullptr;
    QCheckBox *m_debugCheck = nullptr;
    QCheckBox *m_updateCheck = nullptr;
    QCheckBox *m_startImmediatelyCheck = nullptr;
    QSpinBox *m_connectionsSpin = nullptr;
    QSpinBox *m_concurrentSpin = nullptr;
    QCheckBox *m_globalLimitCheck = nullptr;
    QSpinBox *m_globalLimitSpin = nullptr;
    QLabel *m_integrationStatus = nullptr;
};
