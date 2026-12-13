//! Resume fallback prompt: a resume answered with the whole file asks before restarting (ADR-0059).
//!
//! The engine must keep the checkpoint, report `NeedsRestart`, and only a Yes resets the plan.
//! A No leaves the job paused with its bytes; resuming asks again.

mod common;

use anchor_core::{DownloadRequest, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, MIB, Ranges, verify_file};

const SEED: u64 = 45;

fn sized_facts(url: &str, name: &str, total: u64) -> Probe {
    Probe {
        url: url::Url::parse(url).unwrap(),
        total: Some(total),
        // The add dialog was told ranges work; the server then ignores them on the resume.
        ranges_honoured: true,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    }
}

#[tokio::test]
async fn a_resume_answered_with_the_whole_file_asks_before_restarting() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let res = srv
        .file("no-resume.bin")
        .size(size)
        .seed(SEED)
        .ranges(Ranges::Ignore)
        .per_conn_rate(512 * KIB)
        .build();

    let data = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("no-resume.bin")
                .with_probe(sized_facts(res.url(), "no-resume.bin", size)),
        )
        .await
        .unwrap();

    common::wait_for(&job, |s| s.downloaded >= 256 * KIB).await;
    job.pause().await.expect("pause must checkpoint");
    let paused = job.snapshot().await.unwrap();
    assert_eq!(paused.state, JobState::Paused, "{paused:?}");
    assert!(paused.downloaded >= 256 * KIB, "{paused:?}");

    // The resume asks from the checkpoint; the server answers 200 with the whole body. That is
    // the decision point, not a licence to reset.
    job.resume().await.expect("resume must start");
    let waiting = common::wait_for_state(&job, JobState::NeedsRestart).await;
    assert_eq!(waiting.state, JobState::NeedsRestart, "{waiting:?}");
    assert_eq!(
        waiting.restart_reason(),
        Some("ranges"),
        "the box must carry the resume-unsupported wording"
    );
    assert_eq!(
        waiting.downloaded, paused.downloaded,
        "the question must not throw the checkpoint away"
    );

    // No: keep the bytes, pause. Resume asks again, because the server still ignores the range.
    job.restart_from_zero(false)
        .await
        .expect("declining is not an error");
    let declined = job.snapshot().await.unwrap();
    assert_eq!(declined.state, JobState::Paused, "{declined:?}");
    assert_eq!(declined.downloaded, waiting.downloaded);

    job.resume().await.expect("resume after No");
    let asked_again = common::wait_for_state(&job, JobState::NeedsRestart).await;
    assert_eq!(asked_again.state, JobState::NeedsRestart, "{asked_again:?}");

    // Yes: reset the plan and fetch from byte 0. The final file is byte-perfect.
    job.restart_from_zero(true)
        .await
        .expect("restart is not an error");
    let done = common::wait_terminal(&job).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.downloaded, size);
    verify_file(&dir.path().join("no-resume.bin"), SEED, size).unwrap();
}
