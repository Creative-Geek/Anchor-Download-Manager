use std::io::IsTerminal;
use std::path::PathBuf;

use anchor_host::{Host, HostConfig, SingleInstanceStatus};

mod debug_log;

const USAGE: &str = "Usage: anchor-host [--data-dir <path>] [--ipc <address>] [--lifeline-stdin] \
[--standalone] [--nm-host] [--register-nm]";

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Arguments first: the log file lives under the data directory, and that has to be known
    // before `tracing` writes its first line (ADR-0013 decision 4).
    let mut args = std::env::args().skip(1);
    let mut data_dir: Option<PathBuf> = None;
    let mut ipc_address: Option<String> = None;
    let mut nm_host = false;
    let mut register_nm = false;
    let mut lifeline_stdin = false;
    let mut standalone = false;

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--data-dir" => {
                if let Some(dir) = args.next() {
                    data_dir = Some(PathBuf::from(dir));
                }
            }
            "--ipc" => {
                if let Some(ipc) = args.next() {
                    ipc_address = Some(ipc);
                }
            }
            "--lifeline-stdin" => {
                lifeline_stdin = true;
            }
            "--standalone" => {
                standalone = true;
            }
            "--nm-host" => {
                nm_host = true;
            }
            "--register-nm" => {
                register_nm = true;
            }
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(());
            }
            other if other.starts_with("chrome-extension://") => {
                // Chrome passes extension origin as an argument when launching native messaging host
                nm_host = true;
            }
            other if is_firefox_native_messaging_arg(other) => {
                // Firefox passes the manifest path and the add-on id (MDN Native messaging).
                nm_host = true;
            }
            other if other.starts_with("--parent-window=") || other.parse::<u64>().is_ok() => {
                // Optional window handle passed by Chrome on Windows
            }
            other => {
                eprintln!("Unknown argument: {other}");
                eprintln!("{USAGE}");
                std::process::exit(1);
            }
        }
    }

    // ADR-0024: the daemon is the app's private child, so a daemon-mode start has to say who owns
    // it. `--lifeline-stdin` is the app's way (it holds a pipe to this process; the pipe closing
    // is the stop signal, which covers a crashed or killed app that no IPC client could report).
    // `--standalone` is the explicit opt-out for tests and isolated runs. The refusal comes before
    // anything is created or logged: a stray invocation is answered, not half-started.
    if !nm_host && !register_nm && !lifeline_stdin && !standalone {
        eprintln!("anchor-host runs as the app's private daemon (ADR-0024).");
        eprintln!(
            "  --lifeline-stdin   start it the way the app does: it stops when that pipe closes"
        );
        eprintln!("  --standalone       run it on its own, for tests and isolated checks");
        eprintln!("{USAGE}");
        std::process::exit(2);
    }

    // The log file is kept for every run, whether or not the user asked for a debug console (the
    // console is the window's; this process is its windowless child, P-20): the run that
    // misbehaves is usually the one nobody was watching. `--register-nm` keeps no log - it is a
    // one-shot command whose answer is its stdout.
    let effective_data_dir = data_dir
        .clone()
        .unwrap_or_else(HostConfig::default_data_dir);
    let log_name = if nm_host {
        debug_log::BRIDGE_FILE
    } else {
        debug_log::DAEMON_FILE
    };
    let log_sink = if register_nm {
        None
    } else {
        debug_log::sink(&effective_data_dir, log_name)
    };
    let log_attached = log_sink.is_some();
    init_tracing(log_sink);

    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        data_dir = %effective_data_dir.display(),
        nm_host,
        "anchor-host starting"
    );
    if !register_nm {
        if log_attached {
            tracing::info!(
                file = %debug_log::path(&effective_data_dir, log_name).display(),
                "logging to file"
            );
        } else {
            tracing::warn!("the log file could not be opened; logging to stderr alone");
        }
    }

    let config = HostConfig::load_or_create(data_dir, ipc_address)?;

    if register_nm {
        let report = anchor_host::register_native_messaging_manifest(&config, None)?;
        println!(
            "Registered native messaging manifest at: {}",
            report.manifest.display()
        );
        for target in &report.targets {
            match &target.outcome {
                Ok(()) => println!("  {}: registered ({})", target.browser, target.location),
                Err(reason) => println!(
                    "  {}: FAILED - {reason} ({})",
                    target.browser, target.location
                ),
            }
        }
        return Ok(());
    }

    if nm_host {
        let result =
            anchor_host::run_nm_bridge(tokio::io::stdin(), tokio::io::stdout(), &config).await;
        // Exit without returning from `main`: tokio's stdin read runs on a blocking thread that
        // cannot be cancelled, so runtime shutdown would wait for Chrome to close stdin, which it
        // never does for an idle shim (BUG-6). Every reply is already flushed by write_nm_message.
        if let Err(e) = result {
            tracing::error!("native messaging bridge failed: {e}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    // Check single-instance status
    match Host::check_single_instance(&config).await? {
        SingleInstanceStatus::Attached => {
            tracing::info!("another instance is already running; attached");
            return Ok(());
        }
        SingleInstanceStatus::Primary => {
            tracing::info!(ipc = %config.ipc_address, "starting primary host");
        }
    }

    let host = Host::new(config);
    let handle = host.start().await?;
    tracing::info!("listening for IPC connections");

    // The lifeline (ADR-0024): the app holds the write end of this process's stdin and never
    // writes to it, so a read that ends means the app is gone. A plain thread, not tokio's
    // blocking pool: a read that never returns must not hold up the runtime's shutdown (the same
    // lesson as the native-messaging shim's blocking stdin, BUG-6).
    let lifeline = if lifeline_stdin {
        let (gone_tx, gone_rx) = tokio::sync::oneshot::channel::<()>();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut stdin = std::io::stdin();
            let mut buf = [0u8; 64];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => continue,
                }
            }
            let _ = gone_tx.send(());
        });
        Some(gone_rx)
    } else {
        None
    };

    // Ctrl-C, or a client's `shutdown` request (ADR-0023), or the app that owns this process going
    // away (ADR-0024): the window's Exit takes the daemon with it, and so does its crash.
    let mut stopped = handle.stopped();
    let app_gone = async move {
        match lifeline {
            Some(rx) => {
                let _ = rx.await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    tokio::select! {
        result = tokio::signal::ctrl_c() => {
            result?;
        }
        _ = stopped.changed() => {
            tracing::info!("shutdown requested over IPC");
        }
        _ = app_gone => {
            tracing::info!("the app that owns this daemon is gone; stopping");
        }
    }
    tracing::info!("shutting down");
    handle.stop().await?;
    tracing::info!("shutdown complete");

    Ok(())
}

/// Starts `tracing`: stderr always, plus the log file when the host has one.
///
/// The file carries the detailed level all the time: the point of a log kept without being asked
/// for is that the evidence is there after the fact. `RUST_LOG` in the environment still
/// overrides the lot.
fn init_tracing(log_sink: Option<debug_log::StderrAndFile>) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        tracing_subscriber::EnvFilter::new("info,anchor=debug,anchor_host=debug,anchor_core=debug")
    });
    // Escape codes belong on a terminal, never in a file: the sink is one writer shared by both,
    // so a run that keeps a log file gives up colors on the console to keep the file readable.
    let ansi = log_sink.is_none() && std::io::stderr().is_terminal();
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(true)
        .with_ansi(ansi);
    match log_sink {
        Some(sink) => builder.with_writer(sink).init(),
        None => builder.with_writer(std::io::stderr).init(),
    }
}

/// Firefox launches a native messaging host with the manifest path and the add-on id. Neither
/// looks like Chrome's `chrome-extension://` origin, so the host must recognize both or exit with
/// "Unknown argument" before reading a single message (MDN Native messaging; ADR-0116).
fn is_firefox_native_messaging_arg(arg: &str) -> bool {
    arg == anchor_host::FIREFOX_EXTENSION_ID
        || arg.ends_with("com.anchor.host.json")
        || arg.ends_with("com.anchor.host.firefox.json")
}

#[cfg(test)]
mod tests {
    use super::is_firefox_native_messaging_arg;

    #[test]
    fn firefox_native_messaging_arguments_are_recognized() {
        assert!(is_firefox_native_messaging_arg(
            "anchor@anchor-download-manager"
        ));
        assert!(is_firefox_native_messaging_arg(
            "/home/user/.mozilla/native-messaging-hosts/com.anchor.host.json"
        ));
        assert!(is_firefox_native_messaging_arg(
            r"C:\Users\user\AppData\Local\anchor\com.anchor.host.firefox.json"
        ));
        assert!(!is_firefox_native_messaging_arg("chrome-extension://abc/"));
        assert!(!is_firefox_native_messaging_arg("--standalone"));
    }
}
