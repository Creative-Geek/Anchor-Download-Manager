//! The lifeline (ADR-0024): `anchor-host` is the app's private child.
//!
//! These tests drive the real binary — `CARGO_BIN_EXE_anchor-host` — because the behavior under
//! test is a process's own: it refuses to start without an owner, it stops when the pipe the app
//! holds as its stdin closes (which is also what a crashed or killed app looks like), and a
//! `--standalone` run still stops on the app's own `shutdown` action (ADR-0023).

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use anchor_host::{ConnectedClient, HostClient};
use anchor_proto::Action;

fn host_binary() -> &'static str {
    env!("CARGO_BIN_EXE_anchor-host")
}

fn unique_ipc_address(test_name: &str) -> String {
    #[cfg(windows)]
    {
        format!(
            r"\\.\pipe\anchor-lifeline-{}-{}",
            test_name,
            std::process::id()
        )
    }
    #[cfg(unix)]
    {
        std::env::temp_dir()
            .join(format!(
                "anchor-lifeline-{}-{}.sock",
                test_name,
                std::process::id()
            ))
            .to_string_lossy()
            .into_owned()
    }
}

fn spawn_daemon(test_name: &str, data_dir: &Path, extra: &[&str]) -> (Child, String) {
    let ipc = unique_ipc_address(test_name);
    let mut args = vec!["--data-dir", data_dir.to_str().unwrap(), "--ipc", &ipc];
    args.extend_from_slice(extra);
    let child = Command::new(host_binary())
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the host binary must start");
    (child, ipc)
}

/// Waits for the child to end. `Child::wait` is blocking, so it runs on a plain thread; the
/// answer arrives as a message rather than through a poll.
fn wait_for_exit(
    child: Child,
) -> tokio::sync::oneshot::Receiver<std::io::Result<std::process::ExitStatus>> {
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let mut child = child;
        let _ = exit_tx.send(child.wait());
    });
    exit_rx
}

/// Connects and completes the handshake, waiting for the host's first-run order (the token file
/// appears while it comes up). A real process has no in-process readiness event to wait on, so
/// this is a bounded retry; the deadline is what keeps it honest.
async fn connect_with_hello(ipc: &str, data_dir: &Path) -> ConnectedClient {
    let deadline = Duration::from_secs(15);
    tokio::time::timeout(deadline, async {
        loop {
            let token = std::fs::read_to_string(data_dir.join("auth_token"))
                .map(|t| t.trim().to_string())
                .unwrap_or_default();
            if !token.is_empty() {
                let client = HostClient::new(ipc, &token);
                if let Ok(mut conn) = client.connect().await
                    && conn.hello().await.is_ok()
                {
                    return conn;
                }
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("the host must come up and answer the handshake")
}

#[test]
fn daemon_mode_refuses_to_start_without_an_owner() {
    let dir = tempfile::tempdir().unwrap();
    let ipc = unique_ipc_address("no-owner");
    let output = Command::new(host_binary())
        .args(["--data-dir", dir.path().to_str().unwrap(), "--ipc", &ipc])
        .stdin(Stdio::null())
        .output()
        .expect("the host binary must run");

    assert_eq!(
        output.status.code(),
        Some(2),
        "a daemon-mode start with no lifeline and no --standalone must be refused"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--lifeline-stdin") && stderr.contains("--standalone"),
        "the refusal must say how to start it on purpose: {stderr}"
    );
    assert!(
        !dir.path().join("auth_token").exists(),
        "a refused start must not create the data directory's files"
    );
}

#[tokio::test]
async fn the_host_stops_when_the_lifeline_closes() {
    let dir = tempfile::tempdir().unwrap();
    let (child, ipc) = spawn_daemon("lifeline-close", dir.path(), &["--lifeline-stdin"]);

    // Up and serving, so the stop below is about the lifeline and not about a host that never ran.
    let conn = connect_with_hello(&ipc, dir.path()).await;
    drop(conn);

    let exit = wait_for_exit(child);
    // The app going away — Exit, a crash, Task Manager — closes the pipe it holds as our stdin.
    let status = tokio::time::timeout(Duration::from_secs(10), exit)
        .await
        .expect("the host must stop when its lifeline closes")
        .expect("the waiting thread must report")
        .expect("the child must be waitable");
    assert!(
        status.success(),
        "closing the lifeline is a clean stop, not a failure: {status:?}"
    );

    // The process is gone, so a second start on the same pipe is possible again.
    #[cfg(unix)]
    let _ = std::fs::remove_file(&ipc);
}

#[tokio::test]
async fn standalone_runs_without_a_lifeline_and_still_stops_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let (child, ipc) = spawn_daemon("standalone", dir.path(), &["--standalone"]);

    let mut conn = connect_with_hello(&ipc, dir.path()).await;

    let exit = wait_for_exit(child);
    conn.send_request(Action::Shutdown).await.unwrap();
    let status = tokio::time::timeout(Duration::from_secs(10), exit)
        .await
        .expect("shutdown must end the process (ADR-0023)")
        .expect("the waiting thread must report")
        .expect("the child must be waitable");
    assert!(status.success(), "expected a clean stop: {status:?}");
}
