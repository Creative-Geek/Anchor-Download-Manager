//! The add dialog's probe is the add's only look at the server.
//!
//! A job created with those facts must not probe again: a single-stream server is spent by
//! a second request. The testkit server records every request, so "one request" and "a probe and
//! then a transfer" are assertions, not
//! guesses.

mod common;

use anchor_core::{DownloadRequest, JobState, Probe};
use anchor_testkit::{ChaosServer, KIB, verify_file};

const SEED: u64 = 41;
const SIZE: u64 = 2 * KIB + 7;

fn facts_for(res: &anchor_testkit::Resource) -> Probe {
    Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"facts.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    }
}

/// A job created from the dialog's facts starts with the transfer: the server sees one request,
/// not a probe followed by a transfer.
#[tokio::test]
async fn facts_let_the_job_skip_its_own_probe() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("facts.bin")
        .size(SIZE)
        .seed(SEED)
        .unknown_length()
        .build();
    let stats = res.stats();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res.url(), dest.path())
                .with_file_name("facts.bin")
                .with_probe(facts_for(&res)),
        )
        .await
        .expect("an add with facts must not need the server");

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("facts.bin"), SEED, SIZE).unwrap();

    let requests = stats.requests();
    assert_eq!(
        requests.len(),
        1,
        "the transfer must be the server's only request, saw {requests:?}"
    );
    assert_eq!(requests[0].method, "GET");
}

/// The same add without facts keeps the old behaviour: the job's own probe, the identity check
/// before the pass, and the transfer — three requests. This is the shape that spends a
/// single-use link, kept explicit so the difference from the facts path is visible.
#[tokio::test]
async fn no_facts_means_the_job_still_probes() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("facts.bin")
        .size(SIZE)
        .seed(SEED)
        .unknown_length()
        .build();
    let stats = res.stats();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dest.path()).with_file_name("facts.bin"))
        .await
        .expect("the job probes for itself");

    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
    verify_file(&dest.path().join("facts.bin"), SEED, SIZE).unwrap();

    let requests = stats.requests();
    assert_eq!(
        requests.len(),
        3,
        "a job without facts probes for itself, validates, then transfers, saw {requests:?}"
    );
}

/// Control: the same add with a declared size. If this passes, the failure above is specific to
/// an unmeasured body rather than to the test's setup.
#[tokio::test]
async fn known_length_control() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("facts.bin").size(SIZE).seed(SEED).build();
    let data = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dest.path()).with_file_name("facts.bin"))
        .await
        .unwrap();
    let snapshot = common::wait_terminal(&job).await;
    assert_eq!(snapshot.state, JobState::Completed, "{snapshot:?}");
}
