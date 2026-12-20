#pragma once

#include <QByteArray>
#include <QJsonObject>
#include <QObject>
#include <QtGlobal>

class EnvGuard {
public:
    explicit EnvGuard(const char *name)
        : m_name(name)
        , m_hadValue(qEnvironmentVariableIsSet(name))
        , m_oldValue(qgetenv(name))
    {
    }

    ~EnvGuard()
    {
        if (m_hadValue) {
            qputenv(m_name.constData(), m_oldValue);
        } else {
            qunsetenv(m_name.constData());
        }
    }

private:
    QByteArray m_name;
    bool m_hadValue;
    QByteArray m_oldValue;
};

inline QJsonObject requestWithId(const QJsonObject &request)
{
    QJsonObject response;
    response.insert(QStringLiteral("v"), 1);
    response.insert(QStringLiteral("id"), request.value(QStringLiteral("id")));
    response.insert(QStringLiteral("status"), QStringLiteral("ok"));
    return response;
}

class TestAnchorQt : public QObject {
    Q_OBJECT

private slots:
    void initTestCase();
    void platformFontPolicy();
    void jobSummaryParsesTimestamps();
    void jobSummaryFallsBackToCreatedAt();
    void completedEntryNeedsItsOwnFileOnDisk();
    void liveSizeOverridesAStalePrefill();
    void themePalettesHaveTheRightLightness();
    void themeModeResolvesAgainstTheDesktop();
    void logExportArchiveArgumentsKeepTheFolderAndDestination();
    void logExportWritesOneZip();
    void duplicateLookupUsesTheResolvedHandoffAddress();
    void modelFiltersAndCategorises();
    void fileTypesChooseGlyphsAndPreserveCategories();
    void modelSortsByLastTryNewestFirst();
    void filePropertiesShowsParentPageAsLink();
    void filePropertiesKeepsTheRecordedLocation();
    void pathsUseEnvironmentOverrides();
    void hostExecutableInABundleIsTheSibling();
    void handoffStartHintIsRead();
    void hostClientHandshakesAndPolls();
    void routinePollsAreQuietInTheLog();
    void nestedLoopDoesNotStallLaterReplies();
    void hostClientAddFlow();
    void answersReachTheRequestThatAsked();
    void addFlowCategoriesAndThirdChoice();
    void completedProvisionalIsShownNotNumbered();
    void updateVersionComparison();
    void updateManifestParsing();
    void updateEnvelopeSignature();
    void updateOfferDecision();
    void duplicateDialogPreviewFollowsRenameChoice();
    void rememberedPathUpdatesTheHostFolder();
    void rememberPathControlStates();
    void rateTrackerMeasuresJobAndSegments();
    void rateTrackerHoldsThroughABriefGapThenZeroesOnAStall();
    void rateTrackerZeroesAfterAReportedRateStalls();
    void rateTrackerTrustsTheHostZeroAfterABurst();
    void speedAverageIsTimeWeighted();
    void theChangeFeedPushesJobsAndPrompts();
    void anOlderHostWithoutTheFeedFallsBackToPolling();
    void formatMatchesDisplayRules();
    void hlsDurationFormatAndTableColumns();
    void jobStateMappingMatchesDisplayRules();
    void logFileIsAlwaysKeptAndRotates();
    void speedLogRecordsTheGraphsSamples();
    void addDialogFrameMatchesWindowRules();
    void completeDialogGetsUnownedFloatingWindowShape();
    void settingsHidesTheWindowsOnlyDebugConsole();
    void settingsOpensOnTheRequestedTab();
    void aboutCarriesTheLicenseTexts();
    void downloadWindowRestoresSpeedLimiter();
    void downloadWindowPutsMetricsInTheFirstTab();
    void downloadWindowUsesProgressMetricsAndFreezesOnPause();
    void downloadWindowShowsDurationAndEstimateForHls();
    void taskbarProgressTracksTheJobState();
    void refreshAddressFollowsExpiryAndSpliceRules();
    void refreshJobCarriesTheNewAddressAndOnlyWhatWasGiven();
    void aFailureIsAnnouncedOncePerFailure();
    void themeAccentPairKeepsItsContrast();
    void themeAccentOnlyForStylesThatReadIt();
};
