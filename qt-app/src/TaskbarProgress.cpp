#include "TaskbarProgress.h"

#include "JobSummary.h"

#include <QWidget>

#if defined(Q_OS_WIN)
#define NOMINMAX
#include <windows.h>
#include <objbase.h>
#include <shobjidl.h>
#endif

#include <algorithm>

#if defined(Q_OS_WIN)
namespace {

/// The states whose bar carries a value. Indeterminate is a marquee and Error may have no size;
/// the taskbar only wants a value when there is a real total.
bool takesValue(TaskbarProgress::State state)
{
    return state == TaskbarProgress::State::Normal
        || state == TaskbarProgress::State::Paused
        || state == TaskbarProgress::State::Error;
}

} // namespace
#endif

TaskbarProgress::TaskbarProgress(QWidget *window)
    : QObject(window)
    , m_window(window)
{
}

TaskbarProgress::Value TaskbarProgress::valueFor(const JobSummary &job)
{
    Value value;
    const qint64 total = job.total.value_or(0);
    value.completed = std::max<qint64>(0, job.downloaded);
    value.total = total > 0 ? total : 0;

    if (job.isRunning()) {
        // Probing and the final assembly both belong to the same button; before the probe has
        // learned a size there is nothing to fill, so the bar runs as a marquee instead.
        value.state = value.total > 0 ? State::Normal : State::Indeterminate;
    } else if (job.state == QStringLiteral("Paused")
               || job.state == QStringLiteral("Pausing")) {
        // Windows' own copy dialog (the owner's model) pauses the fill yellow; with no known
        // size there is no fill to keep.
        if (value.total > 0) {
            value.state = State::Paused;
        }
    } else if (job.state == QStringLiteral("Failed")
               || job.state == QStringLiteral("NeedsRefresh")
               || job.state == QStringLiteral("NeedsRestart")) {
        // A failed job keeps its bar red at the last position; the box that asks about a resume
        // or a new address is why the button is still there.
        value.state = State::Error;
    }

    return value;
}

TaskbarProgress::Value TaskbarProgress::aggregateFor(const QVector<JobSummary> &jobs)
{
    Value value;
    qint64 completed = 0;
    qint64 total = 0;
    bool running = false;

    for (const JobSummary &job : jobs) {
        if (!job.isRunning()) {
            continue;
        }
        running = true;
        if (job.total && *job.total > 0) {
            completed += std::max<qint64>(0, job.downloaded);
            total += *job.total;
        }
    }

    if (!running) {
        // Only a live transfer puts a bar on the main button. Starting the app with yesterday's
        // paused jobs must not leave a permanent yellow strip there.
        return value;
    }

    value.total = total;
    value.completed = total > 0 ? std::min(completed, total) : 0;
    value.state = total > 0 ? State::Normal : State::Indeterminate;
    return value;
}

void TaskbarProgress::clear()
{
    apply(Value{});
}

bool TaskbarProgress::ensureTaskbar()
{
#if defined(Q_OS_WIN)
    if (m_taskbar) {
        return true;
    }

    ITaskbarList3 *taskbar = nullptr;
    const HRESULT created = CoCreateInstance(CLSID_TaskbarList, nullptr, CLSCTX_INPROC_SERVER,
                                             IID_PPV_ARGS(&taskbar));
    if (FAILED(created) || !taskbar) {
        return false;
    }
    if (FAILED(taskbar->HrInit())) {
        taskbar->Release();
        return false;
    }
    m_taskbar = taskbar;
    return true;
#else
    return false;
#endif
}

void TaskbarProgress::apply(const Value &value)
{
#if defined(Q_OS_WIN)
    if (!m_window) {
        return;
    }

    const HWND window = reinterpret_cast<HWND>(m_window->winId());
    if (!window) {
        return;
    }

    if (value.state == State::None) {
        if (m_taskbar) {
            static_cast<ITaskbarList3 *>(m_taskbar)->SetProgressState(window, TBPF_NOPROGRESS);
        }
        return;
    }

    if (!ensureTaskbar()) {
        return;
    }
    auto *taskbar = static_cast<ITaskbarList3 *>(m_taskbar);

    if (takesValue(value.state) && value.total > 0) {
        taskbar->SetProgressValue(window, static_cast<ULONGLONG>(value.completed),
                                  static_cast<ULONGLONG>(value.total));
    }

    TBPFLAG flag = TBPF_NOPROGRESS;
    switch (value.state) {
    case State::Indeterminate:
        flag = TBPF_INDETERMINATE;
        break;
    case State::Normal:
        flag = TBPF_NORMAL;
        break;
    case State::Paused:
        flag = TBPF_PAUSED;
        break;
    case State::Error:
        flag = TBPF_ERROR;
        break;
    case State::None:
        break;
    }
    taskbar->SetProgressState(window, flag);
#else
    Q_UNUSED(value);
#endif
}
