#pragma once

#include <QObject>
#include <QVector>
#include <QtGlobal>

struct JobSummary;
class QWidget;

/// Windows' taskbar-button progress (`ITaskbarList3`), with the job-state mapping in one place.
///
/// A top-level window owns one of these and feeds it on every refresh. The class compiles to a
/// no-op outside Windows, so the callers and their state rules stay the same on every platform.
/// The value type is separate from the native call so the mapping can be tested without a
/// taskbar (tst_dialogs.cpp).
class TaskbarProgress : public QObject {
public:
    enum class State {
        None,          ///< No bar at all.
        Indeterminate, ///< A running job whose size is not known yet.
        Normal,        ///< Downloading, or assembly at the end.
        Paused,        ///< Stopped by the user; Windows paints this yellow.
        Error,         ///< Failed or waiting for the "download from the beginning?" answer.
    };

    struct Value {
        State state = State::None;
        qint64 completed = 0;
        qint64 total = 0;
    };

    explicit TaskbarProgress(QWidget *window);

    /// One download dialog button: its own job's bytes, in the colour its state calls for.
    static Value valueFor(const JobSummary &job);

    /// The main window's button while downloads are running: the combined bytes of the running
    /// jobs whose size is known, or a marquee when none of them has a size yet.
    static Value aggregateFor(const QVector<JobSummary> &jobs);

    void apply(const Value &value);
    void clear();

private:
    bool ensureTaskbar();

    QWidget *m_window = nullptr;
    /// `ITaskbarList3 *` on Windows; kept opaque so the header does not include shobjidl.h.
#if defined(Q_OS_WIN)
    void *m_taskbar = nullptr;
#endif
};
