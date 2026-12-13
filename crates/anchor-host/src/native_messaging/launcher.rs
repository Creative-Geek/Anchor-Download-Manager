//! Desktop app launcher for browser Native Messaging handoffs when no GUI is running.

use crate::HostConfig;

/// The argument a handoff adds when it starts the app: this process was started for a download,
/// not by the user, so it comes up with its tray icon and no main window, and the add dialog is
/// what appears (P-28; the app reads it in `MainWindow::startedFromHandoff`).
const FROM_HANDOFF_FLAG: &str = "--from-handoff";

/// Starts the desktop app, the way a browser handoff with nothing running must (ADR-0024
/// decision 2).
///
/// A trait so the bridge's start-and-wait behavior is testable without opening a window: the
/// production implementation launches the sibling executable, a test one starts a daemon
/// directly, answers false, or does nothing at all.
pub trait AppLauncher: Send + Sync {
    /// True when the app process was started.
    fn launch(&self, config: &HostConfig) -> bool;
}

/// The production launcher: the sibling `anchor` executable next to the host binary.
pub struct SiblingAppLauncher;

impl AppLauncher for SiblingAppLauncher {
    fn launch(&self, config: &HostConfig) -> bool {
        let Ok(current) = std::env::current_exe() else {
            tracing::warn!("cannot resolve this executable; no app to start for the handoff");
            return false;
        };
        let Some(app) = crate::app_executable_for(&current) else {
            tracing::warn!(
                "no app executable next to {:?}; the handoff stays with the browser",
                current
            );
            return false;
        };

        // Chrome may hold its helper processes in a job object that would end the app with the
        // browser. A breakaway start is asked for first; a job that forbids it makes the launch
        // itself fail, and then the plain launch is still better than no app at all.
        #[cfg(windows)]
        match spawn_app_process(&app, config, true) {
            Ok(child) => {
                tracing::info!(
                    "started the app for the handoff: {:?} (pid {})",
                    app,
                    child.id()
                );
                return true;
            }
            Err(e) if e.raw_os_error() == Some(5) => {
                tracing::info!(
                    "the browser's job object refused a breakaway start ({e}); starting the app plainly"
                );
            }
            Err(e) => {
                tracing::warn!("could not start the app {app:?} for the handoff: {e}");
                return false;
            }
        }

        match spawn_app_process(&app, config, false) {
            Ok(child) => {
                tracing::info!(
                    "started the app for the handoff: {:?} (pid {})",
                    app,
                    child.id()
                );
                true
            }
            Err(e) => {
                tracing::warn!("could not start the app {app:?} for the handoff: {e}");
                false
            }
        }
    }
}

/// The command that starts the app for a handoff, split from the spawn so a test can read what
/// the app is told without starting a process.
#[cfg_attr(not(windows), allow(unused_variables))]
pub(super) fn app_command(
    app: &std::path::Path,
    config: &HostConfig,
    breakaway: bool,
) -> std::process::Command {
    let mut command = std::process::Command::new(app);
    command
        .arg(FROM_HANDOFF_FLAG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if config.data_dir != HostConfig::default_data_dir() {
        command.env("ANCHOR_DATA_DIR", &config.data_dir);
    }
    if config.ipc_address != HostConfig::default_ipc_address() {
        command.env("ANCHOR_IPC", &config.ipc_address);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        /// `CREATE_BREAKAWAY_FROM_JOB`.
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        if breakaway {
            command.creation_flags(CREATE_BREAKAWAY_FROM_JOB);
        }
    }
    command
}

/// Spawns the app with Chrome's pipes and this process's console kept away from it.
///
/// The app resolves its data directory and pipe from the environment, the same contract the Qt
/// client's overrides use, so an isolated host starts an isolated app instead of one pointed at
/// the user's real store.
fn spawn_app_process(
    app: &std::path::Path,
    config: &HostConfig,
    breakaway: bool,
) -> std::io::Result<std::process::Child> {
    app_command(app, config, breakaway).spawn()
}
