//! OPT3 (plan section 5): `--checksum <sha256>` verifies the finished file before publishing.
//!
//! A digest that matches the served bytes completes the download and publishes the file; a
//! digest that does not match leaves the job `Failed` with nothing published in the target
//! directory (only the `.anchor` part file, per I4).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anchor_testkit::{ChaosServer, KIB, fill, verify_file};
use sha2::{Digest, Sha256};
use tokio::process::Command;

const SEED: u64 = 91;
const FILE_NAME: &str = "opt3.bin";
const CHILD_TIMEOUT: Duration = Duration::from_secs(30);

/// The sha256 of the bytes the chaos server serves for `(seed, len)`.
fn served_sha256(seed: u64, len: u64) -> String {
    let mut buf = vec![0u8; len as usize];
    fill(seed, 0, &mut buf);
    Sha256::digest(&buf)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Runs the CLI to completion, failing the test if it hangs.
async fn run_cli<I, S>(args: I) -> std::process::Output
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let child = Command::new(env!("CARGO_BIN_EXE_anchor-cli"))
        .args(args)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn anchor-cli");
    tokio::time::timeout(CHILD_TIMEOUT, child.wait_with_output())
        .await
        .expect("anchor-cli timed out")
        .expect("anchor-cli output")
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Names of the entries in `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read dest dir")
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// The single job the CLI persisted in `data_dir`, as JSON.
async fn only_job(data_dir: &Path) -> serde_json::Value {
    let out = run_cli([
        OsStr::new("list"),
        OsStr::new("--data-dir"),
        data_dir.as_os_str(),
        OsStr::new("--json"),
    ])
    .await;
    assert!(out.status.success(), "list failed: {}", stderr_of(&out));
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).expect("parse list --json");
    let jobs = parsed.as_array().expect("list --json is an array");
    assert_eq!(jobs.len(), 1, "expected exactly one job: {jobs:?}");
    jobs[0].clone()
}

#[tokio::test]
async fn opt3_checksum_verifies_before_publishing() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 256 * KIB;
    let res = srv.file(FILE_NAME).size(size).seed(SEED).build();
    let expected = served_sha256(SEED, size);

    // A. The served bytes hash to `expected`: the download completes and publishes.
    let dir_ok = tempfile::tempdir().unwrap();
    let data_ok = tempfile::tempdir().unwrap();
    let out = run_cli([
        OsStr::new("download"),
        OsStr::new(res.url()),
        OsStr::new("--out"),
        dir_ok.path().as_os_str(),
        OsStr::new("--data-dir"),
        data_ok.path().as_os_str(),
        OsStr::new("--checksum"),
        OsStr::new(expected.as_str()),
    ])
    .await;
    assert!(
        out.status.success(),
        "download with the matching checksum failed: {}",
        stderr_of(&out)
    );
    let published = dir_ok.path().join(FILE_NAME);
    assert!(published.exists(), "matching checksum must publish");
    verify_file(&published, SEED, size).expect("published bytes match the server");
    let job = only_job(data_ok.path()).await;
    assert_eq!(job["state"], "Completed", "job: {job}");
    assert_eq!(job["file_name"], FILE_NAME, "job: {job}");
    assert_eq!(entries(dir_ok.path()), vec![FILE_NAME.to_string()]);

    // B. A wrong digest: the job ends Failed and the target directory gets no result.
    let dir_bad = tempfile::tempdir().unwrap();
    let data_bad = tempfile::tempdir().unwrap();
    let wrong = "0".repeat(64);
    let out = run_cli([
        OsStr::new("download"),
        OsStr::new(res.url()),
        OsStr::new("--out"),
        dir_bad.path().as_os_str(),
        OsStr::new("--data-dir"),
        data_bad.path().as_os_str(),
        OsStr::new("--checksum"),
        OsStr::new(wrong.as_str()),
    ])
    .await;
    assert!(!out.status.success(), "a checksum mismatch must not exit 0");
    let stderr = stderr_of(&out);
    assert!(
        stderr.contains("checksum mismatch"),
        "expected a checksum mismatch on stderr, got: {stderr}"
    );

    let final_path: PathBuf = dir_bad.path().join(FILE_NAME);
    assert!(
        !final_path.exists(),
        "nothing may be published on a mismatch"
    );
    let left = entries(dir_bad.path());
    assert!(
        left.iter().all(|name| name.ends_with(".anchor")),
        "only part files may remain, got: {left:?}"
    );

    let job = only_job(data_bad.path()).await;
    let state = job["state"].as_str().unwrap_or_default();
    assert!(state.starts_with("Failed"), "job: {job}");
    let detail = job["detail"].as_str().unwrap_or_default();
    assert!(
        detail.contains("checksum"),
        "the failure reason must survive: {job}"
    );

    // An obviously malformed digest is rejected before any download starts.
    let out = run_cli([
        OsStr::new("download"),
        OsStr::new(res.url()),
        OsStr::new("--out"),
        dir_bad.path().as_os_str(),
        OsStr::new("--checksum"),
        OsStr::new("not-a-digest"),
    ])
    .await;
    assert!(!out.status.success(), "--checksum must reject junk");
    assert!(
        stderr_of(&out).contains("--checksum"),
        "the error must name the flag: {}",
        stderr_of(&out)
    );
}
