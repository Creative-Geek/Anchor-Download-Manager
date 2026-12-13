//! M4 CLI integration tests: download, list, pause, resume by id, and refresh.
//!
//! Tests verify CLI execution and persistence across separate process runs.

use std::time::{Duration, Instant};

use anchor_testkit::{ChaosServer, KIB, MIB, verify_file};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

const SEED: u64 = 88;
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn cli_download_and_list_json() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("cli_list.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(512 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let exe = env!("CARGO_BIN_EXE_anchor-cli");

    // Spawn download in the background.
    let mut child = Command::new(exe)
        .arg("download")
        .arg(res.url())
        .arg("--out")
        .arg(dir.path())
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json-events")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn anchor-cli download");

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

    // Wait until at least one progress event is emitted.
    let deadline = Instant::now() + CHILD_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = tokio::time::timeout(remaining, line_rx.recv())
            .await
            .expect("timed out waiting for CLI progress event")
            .expect("CLI closed stdout");
        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
            if event["type"] == "progress" {
                break;
            }
        }
    }

    // Now run `anchor-cli list --data-dir <data> --json` from a separate process.
    let list_output = Command::new(exe)
        .arg("list")
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json")
        .output()
        .await
        .expect("run anchor-cli list");

    assert!(list_output.status.success());
    let list_str = String::from_utf8_lossy(&list_output.stdout);
    let jobs: serde_json::Value = serde_json::from_str(&list_str).expect("parse list JSON");
    assert!(jobs.is_array());
    let arr = jobs.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["url"], res.url());

    // Kill download child to clean up.
    let _ = child.kill().await;
}

#[tokio::test]
async fn cli_pause_and_resume_by_id() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("cli_pause_resume.bin")
        .size(size)
        .seed(SEED + 1)
        .per_conn_rate(512 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let exe = env!("CARGO_BIN_EXE_anchor-cli");

    // Spawn download in background
    let mut child = Command::new(exe)
        .arg("download")
        .arg(res.url())
        .arg("--out")
        .arg(dir.path())
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json-events")
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("spawn anchor-cli download");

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
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let line = tokio::time::timeout(remaining, line_rx.recv())
            .await
            .expect("progress wait")
            .expect("stdout closed");
        if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
            if event["type"] == "progress" {
                break;
            }
        }
    }

    // List to obtain job ID
    let list_output = Command::new(exe)
        .arg("list")
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json")
        .output()
        .await
        .expect("run anchor-cli list");

    let jobs: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&list_output.stdout)).unwrap();
    let job_id = jobs[0]["id"].as_str().unwrap().to_string();

    // Pause the job by ID
    let pause_output = Command::new(exe)
        .arg("pause")
        .arg(&job_id)
        .arg("--data-dir")
        .arg(data.path())
        .output()
        .await
        .expect("run anchor-cli pause");
    assert!(pause_output.status.success());

    // Kill download process to simulate process exit after pause
    let _ = child.kill().await;

    // Verify list shows paused
    let list2_output = Command::new(exe)
        .arg("list")
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json")
        .output()
        .await
        .expect("run anchor-cli list");
    let jobs2: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&list2_output.stdout)).unwrap();
    assert_eq!(jobs2[0]["state"], "Paused");

    // Resume the specific job by ID in a new process
    let resume_output = Command::new(exe)
        .arg("resume")
        .arg(&job_id)
        .arg("--data-dir")
        .arg(data.path())
        .output()
        .await
        .expect("run anchor-cli resume by id");
    assert!(resume_output.status.success());

    let final_file = dir.path().join("cli_pause_resume.bin");
    assert!(final_file.exists());
    verify_file(&final_file, SEED + 1, size).unwrap();
}

#[tokio::test]
async fn cli_refresh_surfacing_and_restart() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 2;

    let res1 = srv
        .file("cli_u_orig.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 403)
        .build();

    let res2 = srv.file("cli_u_new.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let exe = env!("CARGO_BIN_EXE_anchor-cli");

    // 1. Run download: hits 403 mid-stream and must exit with distinct code 2 (a source result)
    let download_out = Command::new(exe)
        .arg("download")
        .arg(res1.url())
        .arg("--out")
        .arg(dir.path())
        .arg("--data-dir")
        .arg(data.path())
        .output()
        .await
        .expect("run download");

    assert_eq!(
        download_out.status.code(),
        Some(2),
        "download must exit with code 2 when the address needs refreshing, stderr: {}",
        String::from_utf8_lossy(&download_out.stderr)
    );

    let output_text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&download_out.stdout),
        String::from_utf8_lossy(&download_out.stderr)
    );
    assert!(
        output_text.contains("anchor-cli refresh"),
        "CLI must provide human guidance with exact refresh command, got: {output_text}"
    );

    // 2. Discover job id and verify state via list
    let list_output = Command::new(exe)
        .arg("list")
        .arg("--data-dir")
        .arg(data.path())
        .arg("--json")
        .output()
        .await
        .expect("run list");
    assert!(list_output.status.success());
    let jobs: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&list_output.stdout)).unwrap();
    assert_eq!(jobs.as_array().unwrap().len(), 1);
    let job_id = jobs[0]["id"].as_str().unwrap().to_string();
    // ADR-0071: an expired link is not a state of its own. The stored row loads as a plain
    // failure and keeps its sentence; the exit code and the guidance above carry the meaning.
    assert!(
        jobs[0]["state"].as_str().unwrap().starts_with("Failed"),
        "an expired link lists as a stopped job: {jobs:?}"
    );
    assert!(
        jobs[0]["detail"]
            .as_str()
            .unwrap_or("")
            .contains("refreshing"),
        "the expiry sentence survives the restart: {jobs:?}"
    );

    // 3. Call `anchor-cli refresh <job-id> <new-url> --data-dir <data>`
    let refresh_output = Command::new(exe)
        .arg("refresh")
        .arg(&job_id)
        .arg(res2.url())
        .arg("--data-dir")
        .arg(data.path())
        .output()
        .await
        .expect("run refresh");
    assert!(
        refresh_output.status.success(),
        "refresh must succeed, got err: {}",
        String::from_utf8_lossy(&refresh_output.stderr)
    );

    // 4. Resume the refreshed job
    let resume_output = Command::new(exe)
        .arg("resume")
        .arg(&job_id)
        .arg("--data-dir")
        .arg(data.path())
        .output()
        .await
        .expect("run resume");
    assert!(
        resume_output.status.success(),
        "resume must succeed, got err: {}",
        String::from_utf8_lossy(&resume_output.stderr)
    );

    // 5. Final file published byte-correct
    let final_file = dir.path().join("cli_u_orig.bin");
    assert!(
        final_file.exists(),
        "final file must exist under destination path"
    );
    verify_file(&final_file, seed, size).unwrap();
}
