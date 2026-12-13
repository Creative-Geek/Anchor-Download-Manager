//! M4 scenario tests: URL refresh and validation (U1-U12, including U3b).
//!
//! WRITTEN BEFORE IMPLEMENTATION (AGENTS.md "tests first").
//! These tests define the contract for Milestone 4 (URL refresh, plan 4.7 and 9.4).
//! They are designed to compile cleanly and fail red until M4 is implemented.
//! Do not weaken or delete them.

mod common;

use std::path::Path;

use anchor_core::{DownloadError, DownloadRequest, Engine, FailKind, JobState, RefreshRequest};
use anchor_testkit::{ChaosServer, KIB, MIB, Ranges, verify_file};
use common::{config, engine, wait_for, wait_for_state};
use sha2::{Digest, Sha256};

const SEED: u64 = 44;

async fn engine_with_conns(data_dir: &Path, max_conns: usize) -> Engine {
    let mut cfg = config();
    cfg.max_conns = max_conns;
    Engine::open(cfg, data_dir)
        .await
        .expect("Engine::open must succeed")
}

// ---------------------------------------------------------------- U1

/// U1: Token expires mid-download -> the attempt stops on a source result -> refresh with a new
/// URL -> completes byte-perfect; completed segments not re-served (assert on stats).
#[tokio::test]
async fn u1_token_expires_mid_download_refreshes_and_completes_without_reserving() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 1;

    // Res 1 cuts the stream and fails subsequent requests with 403 once 1 MiB is served.
    let res1 = srv
        .file("u1_expired.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(MIB, 403)
        .build();

    let res2 = srv.file("u1_renewed.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    // The handoff already told the job what it is, as the download window does: the transfer is
    // the job's first request, so the token's allowance is spent on the download rather than on a
    // size check that is thrown away.
    let job = eng
        .enqueue(
            DownloadRequest::new(res1.url(), dir.path())
                .with_probe(thin_facts(res1.url(), "u1_expired.bin")),
        )
        .await
        .unwrap();
    // The job should automatically stop workers, checkpoint progress, and stop on a source result.
    let snap = wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;
    assert_eq!(snap.state, JobState::Failed(FailKind::SourceChanged));
    assert!(
        snap.downloaded >= 768 * KIB,
        "job must have downloaded up to the token cutoff before entering NeedsRefresh, got {}",
        snap.downloaded
    );

    // Refresh with the renewed URL.
    job.refresh(res2.url()).await.unwrap();

    // The job should resume workers and complete byte-perfect.
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, seed, size).unwrap();

    // Efficiency check: completed bytes from res1 are not requested again. A byte total cannot
    // say that — the refresh's own size check pulls a body the window throws away — so this looks
    // at the request the bulk of the file came from.
    let offset = snap.downloaded;
    assert!(
        resumed_from(&res2.stats(), offset, size - offset),
        "res2 must fetch the {} bytes left from offset {offset}, not start over: {:?}",
        size - offset,
        res2.stats().requests()
    );
}

// ---------------------------------------------------------------- U2

/// U2: New URL has different size -> rejected, job unchanged.
#[tokio::test]
async fn u2_new_url_different_size_rejected() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 2;

    let res1 = srv
        .file("u2_orig.bin")
        .size(size)
        .seed(seed)
        .per_conn_rate(MIB)
        .build();

    // Replacement URL has a completely different size.
    let res2 = srv
        .file("u2_wrong_size.bin")
        .size(2 * MIB)
        .seed(seed)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    let downloaded_before = job.snapshot().await.unwrap().downloaded;

    // Refreshing with a different-sized resource must be rejected.
    let err = job.refresh(res2.url()).await.unwrap_err();
    assert!(
        matches!(err, DownloadError::RefreshRejected(_)),
        "expected RefreshRejected error, got {err:?}"
    );

    // Job state and progress must remain untouched.
    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Paused);
    assert_eq!(snap.downloaded, downloaded_before);
    assert_eq!(snap.total, Some(size));
}

// ---------------------------------------------------------------- U2b

/// What the file-info dialog sends when it creates a job at open: the URL and the name, no
/// size and no range support.
fn thin_facts(url: &str, name: &str) -> anchor_core::Probe {
    anchor_core::Probe {
        url: url::Url::parse(url).unwrap(),
        total: None,
        ranges_honoured: false,
        content_disposition: Some(format!("attachment; filename=\"{name}\"")),
        content_type: None,
        etag: None,
        last_modified: None,
    }
}

/// Did the transfer pick up at `offset` rather than start over? The bulk of the file is a ranged
/// request that begins exactly at the byte the previous attempt stopped at and covers at least
/// what is left. Size checks and identity reads are ignored on purpose: they touch the socket
/// whether or not the resume worked, so a byte total cannot tell the two apart.
fn resumed_from(stats: &anchor_testkit::Stats, offset: u64, remaining: u64) -> bool {
    // A resume re-requests the 64-byte seam window before the committed offset and compares it
    // with the bytes on disk before writing. The body therefore starts at most 64 bytes early and
    // serves at most 64 bytes more than the remainder.
    let seam = 64u64.min(offset);
    let started = offset - seam;
    stats.requests().iter().any(|r| match r.range {
        Some((start, end)) => start == started && end + 1 - start >= remaining + seam,
        None => false,
    })
}

/// U2b: A job that never recorded a size (the server declared none) adopts the size a refreshed
/// address declares, keeps the bytes it already has, and completes byte-perfect.
#[tokio::test]
async fn u2b_unknown_size_adopts_the_refreshed_size() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 20;

    let res1 = srv
        .file("u2b_chunked.bin")
        .size(size)
        .seed(seed)
        .unknown_length()
        .per_conn_rate(2 * MIB)
        .build();
    let res2 = srv.file("u2b_renewed.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| s.downloaded >= MIB).await;
    job.pause().await.unwrap();
    let paused = wait_for_state(&job, JobState::Paused).await;
    assert_eq!(
        paused.total, None,
        "a server that declares no length leaves the size unknown: {paused:?}"
    );
    assert!(paused.downloaded >= MIB, "{paused:?}");

    // The refreshed address declares the size; the bytes already pulled must stay.
    job.refresh(res2.url()).await.unwrap();
    let refreshed = job.snapshot().await.unwrap();
    assert_eq!(
        refreshed.total,
        Some(size),
        "the refreshed address's size is adopted: {refreshed:?}"
    );
    assert!(
        refreshed.downloaded >= MIB,
        "the refresh must not drop the bytes already pulled: {refreshed:?}"
    );

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, seed, size).unwrap();

    // The renewed address's transfer must pick up where this one stopped.
    let offset = refreshed.downloaded;
    assert!(
        resumed_from(&res2.stats(), offset, size - offset),
        "the renewed address must fetch the {} bytes left from offset {offset}, not the file \
         again: {:?}",
        size - offset,
        res2.stats().requests()
    );
}

/// U2c: An unknown-size job still rejects a refreshed address that declares less than the bytes
/// already on disk: that is a different file, not a resume.
#[tokio::test]
async fn u2c_unknown_size_refreshed_smaller_than_downloaded_rejected() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 21;

    let res1 = srv
        .file("u2c_chunked.bin")
        .size(size)
        .seed(seed)
        .unknown_length()
        .per_conn_rate(2 * MIB)
        .build();
    let res2 = srv
        .file("u2c_smaller.bin")
        .size(512 * KIB)
        .seed(seed)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| s.downloaded >= MIB).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;
    let downloaded_before = job.snapshot().await.unwrap().downloaded;

    let err = job.refresh(res2.url()).await.unwrap_err();
    assert!(
        matches!(err, DownloadError::RefreshRejected(_)),
        "a declared size below the bytes on disk must be rejected, got {err:?}"
    );

    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Paused);
    assert_eq!(snap.downloaded, downloaded_before);
    assert_eq!(snap.total, None);
}

/// U2d: A handoff job that meets an expired link before its first byte stops on a source result
/// with no size. Refreshing with an address that declares one must recover the row, not answer
/// "different size" for a size the app never had.
#[tokio::test]
async fn u2d_needs_refresh_without_a_size_recovers_from_the_new_address() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 22;

    // Simulate a persistently expired link that still returns 403 through every step of the 403
    // retry ladder.
    let res1 = srv
        .file("u2d_dead.bin")
        .size(size)
        .seed(seed)
        .fail_first_n_requests(10, 403)
        .build();
    let res2 = srv.file("u2d_renewed.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(
            DownloadRequest::new(res1.url(), dir.path())
                .with_probe(thin_facts(res1.url(), "u2d_dead.bin")),
        )
        .await
        .unwrap();

    let expired = wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;
    assert_eq!(expired.downloaded, 0);
    assert_eq!(expired.total, None, "{expired:?}");

    job.refresh(res2.url()).await.unwrap();
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, seed, size).unwrap();

    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Completed);
    assert_eq!(snap.total, Some(size));
}

// ---------------------------------------------------------------- U3

/// U3: New URL same size, different content (visible in the samples) -> rejected by sampling.
#[tokio::test]
async fn u3_new_url_different_content_rejected_by_sampling() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed1 = SEED + 3;
    let seed2 = SEED + 300; // different content from byte 0

    let res1 = srv
        .file("u3_orig.bin")
        .size(size)
        .seed(seed1)
        .per_conn_rate(MIB)
        .build();

    let res2 = srv
        .file("u3_different_content.bin")
        .size(size)
        .seed(seed2)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    // Wait until at least 512 KiB is durably written so sampling has data to compare.
    wait_for(&job, |s| s.downloaded >= 512 * KIB).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    let downloaded_before = job.snapshot().await.unwrap().downloaded;

    // Refreshing must probe and sample K=3 chunks against disk bytes, detecting the mismatch.
    let err = job.refresh(res2.url()).await.unwrap_err();
    assert!(
        matches!(err, DownloadError::RefreshRejected(_)),
        "expected RefreshRejected for content mismatch, got {err:?}"
    );

    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Paused);
    assert_eq!(snap.downloaded, downloaded_before);
}

// ---------------------------------------------------------------- U3b

/// U3b: New URL same size, differs only in an unsampled block -> accepted by sampling,
/// but caught at completion when a checksum is known (documents the limit in 4.7, invariant I4).
#[tokio::test]
async fn u3b_new_url_different_content_unsampled_caught_at_completion() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 4;

    // Compute expected SHA-256 for the original file.
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; 64 * 1024];
    for offset in (0..size).step_by(64 * 1024) {
        let n = (size - offset).min(64 * 1024) as usize;
        anchor_testkit::content::fill(seed, offset, &mut chunk[..n]);
        hasher.update(&chunk[..n]);
    }
    let expected_hash = format!("{:x}", hasher.finalize());

    let res1 = srv
        .file("u3b_orig.bin")
        .size(size)
        .seed(seed)
        .per_conn_rate(MIB)
        .build();

    // res2 has identical content in [0..512 KiB], but has a corrupted range in the tail [3 MiB..3 MiB+64 KiB].
    let res2 = srv
        .file("u3b_corrupt_tail.bin")
        .size(size)
        .seed(seed)
        .corrupt_range(3 * MIB, 3 * MIB + 64 * KIB, SEED + 999)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res1.url(), dir.path()).with_checksum("sha256", &expected_hash);

    let job = eng.enqueue(req).await.unwrap();

    // Pause when ~512 KiB is downloaded.
    wait_for(&job, |s| s.downloaded >= 512 * KIB).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // Sampling verifies downloaded regions [0..512 KiB], which match perfectly, so refresh succeeds.
    job.refresh(res2.url()).await.unwrap();

    // Resume downloading the rest of the file.
    job.resume().await.unwrap();

    // Completion verification MUST catch the checksum mismatch (I4).
    let join_res = job.join().await;
    let snap = job.snapshot().await.unwrap();

    assert!(
        join_res.is_err() || matches!(snap.state, JobState::Failed(FailKind::ChecksumMismatch)),
        "completion verification must fail when checksum does not match, got join={join_res:?}, state={:?}",
        snap.state
    );

    // Final file must NOT be published.
    assert!(
        !dir.path().join("u3b_orig.bin").exists(),
        "corrupted file must never be published under final name (I4)"
    );
}

// ---------------------------------------------------------------- U4

/// U4: New URL same content, different ETag/host/path -> accepted with warning.
#[tokio::test]
async fn u4_new_url_different_etag_accepted() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 5;

    let res1 = srv
        .file("u4_orig.bin")
        .size(size)
        .seed(seed)
        .etag("\"cdn-etag-1\"")
        .per_conn_rate(MIB)
        .build();

    let res2 = srv
        .file("u4_new_cdn.bin")
        .size(size)
        .seed(seed)
        .etag("\"cdn-etag-2\"")
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // ETag difference produces a warning/hint, not a rejection.
    job.refresh(res2.url()).await.unwrap();

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- U5

/// U5: New URL requires a new cookie/header -> supplied in the dialog, accepted.
#[tokio::test]
async fn u5_new_url_requires_new_cookie_header() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 6;

    let res1 = srv
        .file("u5_orig.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 401)
        .build();

    let res2 = srv
        .file("u5_authenticated.bin")
        .size(size)
        .seed(seed)
        .require_header("authorization", "Bearer new-token-xyz")
        .require_cookie("session=valid_m4")
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;

    // Refreshing without the required headers should fail.
    let err = job.refresh(res2.url()).await.unwrap_err();
    assert!(
        matches!(
            err,
            DownloadError::RefreshRejected(_) | DownloadError::Http(401)
        ),
        "refresh without required auth must be rejected, got {err:?}"
    );

    // Refreshing with the proper headers succeeds.
    let refresh_req = RefreshRequest::new(res2.url())
        .with_header("Authorization", "Bearer new-token-xyz")
        .with_header("Cookie", "session=valid_m4");

    job.refresh(refresh_req).await.unwrap();

    let done = job.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- U6

/// U6: Refresh while paused -> applies on resume.
#[tokio::test]
async fn u6_refresh_while_paused_applies_on_resume() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 7;

    let res1 = srv
        .file("u6_orig.bin")
        .size(size)
        .seed(seed)
        .per_conn_rate(512 * KIB)
        .build();

    let res2 = srv.file("u6_target.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // Refresh while in Paused state.
    job.refresh(res2.url()).await.unwrap();

    // Job state should remain Paused until explicit resume.
    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Paused);
    assert_eq!(snap.url, res2.url());

    job.resume().await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- U7

/// U7: Refresh while workers are active (race) -> no corruption, no deadlock.
#[tokio::test]
async fn u7_refresh_while_workers_active_race() {
    let iterations = std::env::var("ANCHOR_U7_ITERATIONS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(5);

    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let exe_dir = tempfile::tempdir().unwrap();

    for i in 0..iterations {
        let seed = SEED + 700 + i as u64;
        let res1 = srv
            .file(&format!("u7_race1_{i}.bin"))
            .size(size)
            .seed(seed)
            .per_conn_rate(MIB)
            .build();

        let res2 = srv
            .file(&format!("u7_race2_{i}.bin"))
            .size(size)
            .seed(seed)
            .build();

        let data = tempfile::tempdir().unwrap();
        let eng = engine_with_conns(data.path(), 4).await;

        let job = eng
            .enqueue(DownloadRequest::new(res1.url(), exe_dir.path()))
            .await
            .unwrap();

        // Wait until workers are actively downloading.
        wait_for(&job, |s| {
            s.state == JobState::Downloading && s.downloaded > 0
        })
        .await;

        // Immediately refresh while workers are in flight.
        job.refresh(res2.url()).await.unwrap();

        // Must complete cleanly without deadlocks or corrupt data.
        let done = job.join().await.unwrap();
        assert_eq!(done.size, size);
        verify_file(&done.path, seed, size).unwrap();
    }
}

// ---------------------------------------------------------------- U8

/// U8: Refresh through a redirect chain to a different host.
#[tokio::test]
async fn u8_refresh_through_redirect_chain_different_host() {
    let srv1 = ChaosServer::start().await.unwrap();
    let srv2 = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 8;

    let res_orig = srv1
        .file("u8_orig.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 403)
        .build();

    let res_final = srv2.file("u8_final.bin").size(size).seed(seed).build();

    // Redirect chain: srv1/hop1 -> srv1/hop2 -> srv2/u8_final.bin
    let hop2_url = srv1.redirect("hop2", 307, res_final.url());
    let hop1_url = srv1.redirect("hop1", 302, &hop2_url);

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res_orig.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;

    // Refresh using the first redirect URL.
    job.refresh(hop1_url).await.unwrap();

    let done = job.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- U9

/// U9: Refresh when 0 bytes downloaded and when only the last segment remains.
#[tokio::test]
async fn u9_refresh_at_boundaries_zero_bytes_and_last_segment() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;

    // Case A: 0 bytes downloaded
    {
        let seed_a = SEED + 91;
        let res1 = srv.file("u9_zero_1.bin").size(size).seed(seed_a).build();
        let res2 = srv.file("u9_zero_2.bin").size(size).seed(seed_a).build();

        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let eng = engine(data.path()).await;

        let job = eng
            .enqueue(DownloadRequest::new(res1.url(), dir.path()))
            .await
            .unwrap();

        // Pause immediately before bytes arrive.
        job.pause().await.unwrap();
        wait_for_state(&job, JobState::Paused).await;

        // Refresh at 0 bytes downloaded: sampling handles 0 bytes cleanly.
        job.refresh(res2.url()).await.unwrap();
        job.resume().await.unwrap();

        let done = job.join().await.unwrap();
        verify_file(&done.path, seed_a, size).unwrap();
    }

    // Case B: Last segment remains (~95% downloaded)
    {
        let seed_b = SEED + 92;
        let res1 = srv
            .file("u9_tail_1.bin")
            .size(size)
            .seed(seed_b)
            .per_conn_rate(MIB)
            .build();
        let res2 = srv.file("u9_tail_2.bin").size(size).seed(seed_b).build();

        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let eng = engine(data.path()).await;

        let job = eng
            .enqueue(DownloadRequest::new(res1.url(), dir.path()))
            .await
            .unwrap();

        wait_for(&job, |s| s.downloaded >= (size * 90 / 100)).await;
        job.pause().await.unwrap();
        wait_for_state(&job, JobState::Paused).await;

        job.refresh(res2.url()).await.unwrap();
        job.resume().await.unwrap();

        let done = job.join().await.unwrap();
        verify_file(&done.path, seed_b, size).unwrap();
    }
}

// ---------------------------------------------------------------- U10

/// U10: Refresh with a server that doesn't support ranges -> handled per 4.7(3).
#[tokio::test]
async fn u10_refresh_server_ignores_ranges() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 4 * MIB;
    let seed = SEED + 10;

    let res1 = srv
        .file("u10_orig.bin")
        .size(size)
        .seed(seed)
        .per_conn_rate(MIB)
        .build();

    // Server ignores Range header and returns 200 with the full body.
    let res2 = srv
        .file("u10_no_range.bin")
        .size(size)
        .seed(seed)
        .ranges(Ranges::Ignore)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let job = eng
        .enqueue(DownloadRequest::new(res1.url(), dir.path()))
        .await
        .unwrap();

    wait_for(&job, |s| s.downloaded >= MIB).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // Refreshing a partially downloaded multi-segment job with a non-range server must fail/warn cleanly.
    let err = job.refresh(res2.url()).await.unwrap_err();
    assert!(
        matches!(err, DownloadError::RefreshRejected(_)),
        "refreshing with non-range server should be rejected for multi-segment jobs, got {err:?}"
    );
}

// ---------------------------------------------------------------- U11

/// U11: after a restart, an expired-link job is simply a stopped job: its sentence survived, it
/// is still resumable, and `refresh` applies a new address (ADR-0071 — expiry is not a state, so
/// nothing state-shaped has to survive; the failure kind is not round-tripped by the store).
#[tokio::test]
async fn u11_refresh_persists_across_restart() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 11;

    let res1 = srv
        .file("u11_expired.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 403)
        .build();

    let res2 = srv.file("u11_refreshed.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();

    let job_id = {
        let eng = engine(data.path()).await;
        let job = eng
            .enqueue(DownloadRequest::new(res1.url(), dir.path()))
            .await
            .unwrap();

        wait_for(&job, |s| {
            s.state == JobState::Failed(FailKind::SourceChanged)
        })
        .await;
        let id = job.id().to_string();
        drop(eng); // Simulate application shutdown while the job is stopped on an expiry result
        id
    };

    // Reopen engine after restart
    let eng2 = engine(data.path()).await;
    let job2 = eng2.job(&job_id).await.unwrap();

    let snap = job2.snapshot().await.unwrap();
    assert!(
        matches!(snap.state, JobState::Failed(_)),
        "an expired link loads as a stopped job, not a state of its own: {snap:?}"
    );
    let detail = snap.detail.as_deref().unwrap_or("");
    assert!(
        detail.contains("refreshing"),
        "the expiry sentence survives the restart: {snap:?}"
    );

    // Refresh can now be performed on the restored job
    job2.refresh(res2.url()).await.unwrap();

    let done = job2.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- U12

/// U12: Secrets: old and new cookies/tokens are not written to logs or source_history (I9).
#[tokio::test]
async fn u12_secrets_not_leaked_to_logs_or_history() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 12;

    let secret_token_1 = "top-secret-orig-token-12345";
    let secret_cookie_1 = "session_cookie_orig_abcde";
    let secret_token_2 = "top-secret-renewed-token-67890";
    let secret_cookie_2 = "session_cookie_renewed_fghij";

    let res1 = srv
        .file("u12_orig.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 401)
        .build();

    let res2 = srv.file("u12_new.bin").size(size).seed(seed).build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res1.url(), dir.path())
        .with_header("Authorization", format!("Bearer {secret_token_1}"))
        .with_header("Cookie", format!("auth={secret_cookie_1}"));

    let job = eng.enqueue(req).await.unwrap();

    wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;

    let refresh_req = RefreshRequest::new(res2.url())
        .with_header("Authorization", format!("Bearer {secret_token_2}"))
        .with_header("Cookie", format!("auth={secret_cookie_2}"));

    job.refresh(refresh_req).await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();

    // Check source_history table directly via rusqlite
    let db_path = Engine::database_path(data.path());
    let conn = rusqlite::Connection::open(&db_path).unwrap();

    let mut stmt = conn
        .prepare("SELECT host, reason FROM source_history")
        .unwrap();
    let rows = stmt
        .query_map([], |row| {
            let host: String = row.get(0)?;
            let reason: Option<String> = row.get(1)?;
            Ok((host, reason))
        })
        .unwrap();

    for row in rows {
        let (host, reason) = row.unwrap();
        assert!(
            !host.contains(secret_token_1)
                && !host.contains(secret_token_2)
                && !host.contains(secret_cookie_1)
                && !host.contains(secret_cookie_2),
            "source_history.host must not contain secrets: {host}"
        );
        if let Some(r) = reason {
            assert!(
                !r.contains(secret_token_1)
                    && !r.contains(secret_token_2)
                    && !r.contains(secret_cookie_1)
                    && !r.contains(secret_cookie_2),
                "source_history.reason must not contain secrets: {r}"
            );
        }
    }

    // request_context for completed jobs must be deleted (I9)
    let ctx_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM request_context WHERE job_id = ?1",
            [&job.id()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        ctx_count, 0,
        "request_context secrets must be deleted on completion (I9)"
    );
}

// ---------------------------------------------------------------- U13

/// U13: Transient failures (5xx, connection reset, timeout, 408) must NOT stop on a source
/// result; they retry with backoff and complete byte-perfect.
/// Only 401/403/410 (and mid-stream 404 after bytes received) end the attempt that way.
#[tokio::test]
async fn u13_transient_failures_retry_and_do_not_trigger_needs_refresh() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 13;

    // Resource with transient 503 on first 2 requests, and a mid-stream connection reset
    // on conn 1 after 256 KiB.
    let res = srv
        .file("u13_transient.bin")
        .size(size)
        .seed(seed)
        .fail_first_n_requests(2, 503)
        .drop_conn_after(1, 256 * KIB)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let mut cfg = config();
    cfg.max_retries = 5;
    let eng = Engine::open(cfg, data.path()).await.unwrap();

    let job = eng
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();

    // Verify that while downloading with retries, the job NEVER stops on a source result.
    // It should complete cleanly.
    let done = job.join().await.unwrap();
    assert_eq!(done.size, size);
    verify_file(&done.path, seed, size).unwrap();

    let snap = job.snapshot().await.unwrap();
    assert_eq!(snap.state, JobState::Completed);
}

// ---------------------------------------------------------------- U14

/// U14: Manual refresh without headers preserves existing cookies and Referer.
#[tokio::test]
async fn u14_manual_refresh_without_headers_preserves_cookies_and_referer() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 14;

    let res1 = srv
        .file("u14_orig.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 403)
        .build();

    let res2 = srv
        .file("u14_new.bin")
        .size(size)
        .seed(seed)
        .require_header("Cookie", "session=keep_me")
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    let req = DownloadRequest::new(res1.url(), dir.path())
        .with_header("Cookie", "session=keep_me")
        .with_header("Referer", "https://example.com/releases");

    let job = eng.enqueue(req).await.unwrap();
    let snap = wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;
    assert_eq!(
        snap.referer.as_deref(),
        Some("https://example.com/releases")
    );

    // Refresh with URL only (no headers); preserved Cookie header satisfies res2's requirement.
    job.refresh(res2.url()).await.unwrap();
    let done = job.join().await.unwrap();
    verify_file(&done.path, seed, size).unwrap();
}

// ---------------------------------------------------------------- U15

/// U15: Server returning `text/html` instead of binary on a partial download fails the attempt
/// (ADR-0071 decision 5 — the page is never saved), and a refresh that also answers with a page is
/// rejected.
#[tokio::test]
async fn u15_html_response_on_partial_download_rejected_or_needs_refresh() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 2 * MIB;
    let seed = SEED + 15;

    let res1 = srv
        .file("u15_orig.bin")
        .size(size)
        .seed(seed)
        .fail_after_bytes(512 * KIB, 403)
        .build();

    let res_html = srv
        .file("u15_login.bin")
        .size(size)
        .seed(seed)
        .content_type("text/html; charset=utf-8")
        .build();

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = engine(data.path()).await;

    // Facts from the handoff, as the window sends them, so the transfer is the first request and
    // the cut really lands in the middle of a download rather than before it starts.
    let job = eng
        .enqueue(
            DownloadRequest::new(res1.url(), dir.path())
                .with_probe(thin_facts(res1.url(), "u15_orig.bin")),
        )
        .await
        .unwrap();
    wait_for(&job, |s| {
        s.state == JobState::Failed(FailKind::SourceChanged)
    })
    .await;

    let err = job.refresh(res_html.url()).await.unwrap_err();
    assert!(
        matches!(err, DownloadError::RefreshRejected(_)),
        "expected RefreshRejected for text/html response on binary target, got {err:?}"
    );
}
