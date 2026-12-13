//! 64-byte resume-seam check: a resumed reply must reproduce the bytes already stored just before
//! the resume point before anything is written.

mod common;

use std::io::{Seek, SeekFrom, Write};

use anchor_core::{DownloadRequest, Engine, EngineConfig, JobState, NOTICE_SINGLE_STREAM, Probe};
use anchor_testkit::{ChaosServer, KIB, MIB, verify_file};

const SEED: u64 = 77;

/// The stored bytes at the seam no longer match the server's reply (the file behind the address
/// was replaced, or the local tail was damaged). The first two replies are discarded and asked for
/// again without writing; the third asks the corruption restart prompt: Yes restarts from zero, No
/// keeps the bytes and pauses (ADR-0078). Nothing is thrown away without the user's answer.
#[tokio::test]
async fn a_resumed_reply_must_reproduce_the_stored_seam() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("seam.bin")
        .size(size)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    common::wait_for(&job, |s| s.downloaded >= MIB).await;
    job.pause().await.unwrap();
    let paused = common::wait_for_state(&job, JobState::Paused).await;
    let offset = paused.downloaded;
    assert!(
        offset >= MIB,
        "the pause must leave a committed prefix: {paused:?}"
    );

    // Damage the last 64 stored bytes: that is the reference the resumed reply must reproduce.
    let seam = 64u64.min(offset);
    let part = paused
        .part_path
        .clone()
        .expect("a paused job keeps its part file");
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .expect("the paused part file must be writable");
        file.seek(SeekFrom::Start(offset - seam)).unwrap();
        file.write_all(&vec![0xA5; seam as usize]).unwrap();
        file.sync_all().unwrap();
    }

    job.resume().await.unwrap();
    let waiting = common::wait_for_state(&job, JobState::NeedsRestart).await;
    assert_eq!(
        waiting.state,
        JobState::NeedsRestart,
        "the third mismatch must ask the corruption restart prompt: {waiting:?}"
    );
    assert_eq!(
        waiting.restart_reason(),
        Some("corruption"),
        "the prompt must carry the corruption-restart wording: {waiting:?}"
    );
    assert!(
        waiting.notice.is_none(),
        "the question is the communication; no silent-collapse notice: {waiting:?}"
    );
    assert!(
        !dir.path().join("seam.bin").exists(),
        "a job waiting for the answer publishes nothing"
    );

    let seam_requests = res
        .stats()
        .requests()
        .into_iter()
        .filter(|r| matches!(r.range, Some((start, _)) if start == offset - seam))
        .count();
    assert_eq!(
        seam_requests,
        3,
        "two silent rewinds, then the question: {:?}",
        res.stats().requests()
    );

    // No keeps the bytes and pauses (ADR-0059). The counter is not reset by a pause, so the next
    // resume re-checks the seam once and asks again at once — no fresh pair of silent rewinds.
    job.restart_from_zero(false).await.unwrap();
    let paused_again = common::wait_for_state(&job, JobState::Paused).await;
    assert_eq!(
        paused_again.downloaded, offset,
        "No must keep every byte: {paused_again:?}"
    );
    job.resume().await.unwrap();
    let waiting_again = common::wait_for_state(&job, JobState::NeedsRestart).await;
    assert_eq!(
        waiting_again.restart_reason(),
        Some("corruption"),
        "the next resume asks again instead of buying two more silent rewinds: {waiting_again:?}"
    );
    let seam_requests = res
        .stats()
        .requests()
        .into_iter()
        .filter(|r| matches!(r.range, Some((start, _)) if start == offset - seam))
        .count();
    assert_eq!(
        seam_requests,
        4,
        "one seam check on the resume, then the question: {:?}",
        res.stats().requests()
    );

    // Yes: throw the bytes away and fetch the file from the beginning.
    job.restart_from_zero(true).await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, SEED, size).unwrap();
}

/// A server that starts serving a different revision to a later connection is caught while the
/// download is still running: the parent's read-ahead past the split and the child's stored start
/// disagree. Single-stream collapse keeps the FIRST connection's open response and streams the rest
/// of the file from it, so the finished file is one consistent revision, no bytes are thrown away
/// and the user is never asked to start over (ADR-0077).
#[tokio::test]
async fn a_mid_flight_different_file_is_caught_at_the_split_seam() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 8 * MIB;
    let res = srv
        .file("mixed.bin")
        .size(size)
        .seed(SEED + 2)
        .per_conn_rate(MIB)
        .corrupt_range_after_requests(0, size, SEED + 99, 1)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let facts = Probe {
        url: url::Url::parse(res.url()).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"mixed.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };
    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_probe(facts))
        .await
        .unwrap();

    let done = common::wait_for_state(&job, JobState::Completed).await;
    assert_eq!(
        done.state,
        JobState::Completed,
        "a false positive must not stop the download: {done:?}"
    );
    assert_eq!(
        done.notice.as_deref(),
        Some(NOTICE_SINGLE_STREAM),
        "the collapse is announced: {done:?}"
    );
    let completed = job.join().await.unwrap();
    // The whole file is the FIRST connection's revision, not a stitch of two revisions. A restart
    // from zero would have fetched the second (corrupt) revision and failed this check.
    verify_file(&completed.path, SEED + 2, size).unwrap();
}

/// A resume whose stored seam is a hole (the volume filled before the last write landed) must
/// not throw the whole plan away. When no live first response exists to carry the tail,
/// the engine steps back to a point the server agrees with, keeps the prefix, and
/// continues on one connection (ADR-0098). The damaged 64 bytes are re-downloaded.
#[tokio::test]
async fn a_resume_seam_hole_rewinds_and_keeps_the_prefix() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 16 * MIB;
    let res = srv
        .file("hole.bin")
        .size(size)
        .seed(SEED + 3)
        .per_conn_rate(2 * MIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    common::wait_for(&job, |s| {
        s.downloaded >= 4 * MIB
            && s.segments
                .iter()
                .any(|g| g.start > 0 && g.done >= 256 * KIB)
    })
    .await;
    job.pause().await.unwrap();
    let paused = common::wait_for_state(&job, JobState::Paused).await;
    let child = paused
        .segments
        .iter()
        .filter(|g| g.start > 0 && g.done >= 256 * KIB)
        .max_by_key(|g| g.start)
        .expect("the split must leave a non-zero child with bytes");

    // Damage the child's stored tail: the resume's 64-byte check now reads zeros/invalid bytes.
    let seam = 64u64;
    let at = child.start + child.done - seam;
    eprintln!(
        "child {}..{} done {}; damage at {at}",
        child.start, child.end, child.done
    );
    let part = paused
        .part_path
        .clone()
        .expect("a paused job keeps its part file");
    {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&part)
            .expect("the paused part file must be writable");
        file.seek(SeekFrom::Start(at)).unwrap();
        file.write_all(&vec![0xA5; seam as usize]).unwrap();
        file.sync_all().unwrap();
    }

    let seen = res.stats().requests().len();
    job.resume().await.unwrap();
    let done = common::wait_for_state(&job, JobState::Completed).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(
        done.notice.as_deref(),
        Some(NOTICE_SINGLE_STREAM),
        "the rewind continues on one connection: {done:?}"
    );
    let completed = job.join().await.unwrap();
    verify_file(&completed.path, SEED + 3, size).unwrap();

    // A rewind re-requests a point above zero; a restart from zero would ask without a range.
    let requests = res.stats().requests();
    assert!(
        !requests[seen..].iter().any(|r| r.range.is_none()),
        "the prefix must be kept; no unranged restart request after the pause: {:?}",
        &requests[seen..]
    );
}

/// A clean resume crosses the seam without writing the overlapping window twice: the file stays
/// byte-perfect and the request starts exactly 64 bytes before the committed offset.
#[tokio::test]
async fn a_clean_resume_crosses_the_seam_and_completes() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let res = srv
        .file("clean.bin")
        .size(size)
        .seed(SEED + 1)
        .per_conn_rate(MIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    common::wait_for(&job, |s| s.downloaded >= MIB).await;
    job.pause().await.unwrap();
    let paused = common::wait_for_state(&job, JobState::Paused).await;
    let offset = paused.downloaded;

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, SEED + 1, size).unwrap();

    let seam = 64u64.min(offset);
    let requests = res.stats().requests();
    assert!(
        requests
            .iter()
            .any(|r| matches!(r.range, Some((start, _)) if start == offset - seam)),
        "the resume must re-ask the seam window: {requests:?}"
    );
}
