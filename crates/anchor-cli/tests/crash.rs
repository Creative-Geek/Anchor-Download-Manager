//! M2 CLI crash-recovery scenarios: R2 (process kill) and R9 (post-publish DB crash).
//!
//! Exercised through the CLI because dropping a Tokio future does not simulate a process
//! death (file descriptors stay open, no `TerminateProcess`).
//!
//! Child processes are handled with `tokio::process` and every wait is bounded by
//! `tokio::time::timeout`. Blocking `std::process` waits would starve the single-threaded
//! test runtime — the chaos server lives on it, so a blocked test thread deadlocks the
//! very download it is waiting for.

use std::time::{Duration, Instant};

use anchor_testkit::{ChaosServer, MIB, verify_file};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

const SEED: u64 = 51;
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------- R2

/// R2 seeded process-kill points. A CLI process is terminated at one of 50 deterministic
/// progress targets; reopening the same database must recover and publish verified bytes.
/// `ANCHOR_CRASH_ITERATIONS` can lower the iteration count for a local smoke run, but CI's
/// default is the plan-pinned 50.
#[tokio::test]
async fn r2_killed_cli_resumes_from_durable_checkpoint() {
    let iterations = std::env::var("ANCHOR_CRASH_ITERATIONS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(50);
    assert!((1..=50).contains(&iterations));

    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let dir = tempfile::tempdir().unwrap();
    let exe = env!("CARGO_BIN_EXE_anchor-cli");

    for i in 0..iterations {
        let data = tempfile::tempdir().unwrap();
        let res = srv
            .file(&format!("r2/{i}.bin"))
            .size(size)
            .seed(SEED + i as u64)
            .build();
        let kill_at = (i as u64 * 7919 % 70 + 20) * size / 100;
        let mut child = Command::new(exe)
            .arg("download")
            .arg(res.url())
            .arg("--out")
            .arg(dir.path())
            .arg("--data-dir")
            .arg(data.path())
            .arg("--json-events")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("start anchor-cli");

        let stdout = child.stdout.take().expect("piped stdout");
        let (line_tx, mut line_rx) = mpsc::channel(64);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if line_tx.send(line).await.is_err() {
                    break;
                }
            }
        });

        let deadline = Instant::now() + CHILD_TIMEOUT;
        let mut kill_now = false;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let line = tokio::time::timeout(remaining, line_rx.recv())
                .await
                .unwrap_or_else(|_| {
                    panic!("iteration {i}: timed out waiting for CLI progress event")
                })
                .unwrap_or_else(|| panic!("iteration {i}: CLI closed stdout unexpectedly"));
            let event: serde_json::Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if event["type"] == "progress" && event["downloaded"].as_u64().unwrap_or(0) >= kill_at {
                kill_now = true;
                break;
            }
            if event["type"] == "completed" {
                break;
            }
        }

        if kill_now {
            child.kill().await.expect("kill anchor-cli");
        }
        let status = child
            .wait()
            .await
            .expect("wait for anchor-cli after kill point");
        assert!(
            kill_now || status.success(),
            "iteration {i}: CLI exited with {status} before its kill point"
        );

        // The resume command discovers persisted jobs and finishes any interrupted job.
        let resume = Command::new(exe)
            .arg("resume")
            .arg("--data-dir")
            .arg(data.path())
            .arg("--json-events")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("start anchor-cli resume");
        let output = tokio::time::timeout(CHILD_TIMEOUT, resume.wait_with_output())
            .await
            .unwrap_or_else(|_| panic!("resume timed out at iteration {i}"))
            .expect("resume child runs");
        assert!(
            output.status.success(),
            "resume failed at iteration {i}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let path = dir.path().join(format!("{i}.bin"));
        verify_file(&path, SEED + i as u64, size).unwrap();
    }
}

// ---------------------------------------------------------------- R9

/// R9 crash in the publication window: after the file appears under its final name, before
/// the database records completion (plan 4.5 step 4). Armed through the failpoint
/// environment variable; startup must reconcile the final file and mark the job complete
/// instead of re-downloading it.
#[cfg(feature = "failpoints")]
#[tokio::test]
async fn r9_crash_after_publish_recovers_as_completed() {
    let srv = ChaosServer::start().await.unwrap();
    let size = MIB;
    let res = srv.file("r9.bin").size(size).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let exe = env!("CARGO_BIN_EXE_anchor-cli");

    let child = Command::new(exe)
        .arg("download")
        .arg(res.url())
        .arg("--out")
        .arg(dir.path())
        .arg("--data-dir")
        .arg(data.path())
        .env("FAILPOINTS", "after_rename_before_db=panic")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start failpoint child");
    let output = tokio::time::timeout(CHILD_TIMEOUT, child.wait_with_output())
        .await
        .expect("failpoint child must exit, not hang")
        .expect("failpoint child runs");
    assert!(
        !output.status.success(),
        "the failpoint must terminate the child"
    );

    let resume = Command::new(exe)
        .arg("resume")
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json-events")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("start recovery child");
    let output = tokio::time::timeout(CHILD_TIMEOUT, resume.wait_with_output())
        .await
        .expect("recovery child must exit, not hang")
        .expect("recovery child runs");
    assert!(
        output.status.success(),
        "recovery failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let path = dir.path().join("r9.bin");
    verify_file(&path, SEED, size).unwrap();
}
