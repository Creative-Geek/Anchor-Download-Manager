//! AF3 file-exists scenarios (docs/plan.md §9.4, ADR-0018).
//!
//! WRITTEN BEFORE THE IMPLEMENTATION (AGENTS.md "tests first"). They drive the engine only
//! through its public API and a `ChaosServer`, so a green run is evidence about behaviour — the
//! policy governs, not a dialog in the app.
//!
//! Not covered here, on purpose: AF3i (the question is asked again every time) and AF3j (the
//! dialog's shape) are app-level and live in the Qt front end (`qt-app/tests/`).

mod common;

use std::path::Path;

use anchor_core::{DownloadError, DownloadRequest, ExistsPolicy, JobState};
use anchor_testkit::{ChaosServer, MIB, verify_file};
use common::{engine, listing, wait_for, wait_for_state, wait_terminal};

const SEED: u64 = 77;
const SIZE: u64 = 2 * MIB;

fn parts_in(dir: &Path) -> Vec<String> {
    listing(dir)
        .into_iter()
        .filter(|n| n.ends_with(".anchor"))
        .collect()
}

/// AF3a: the name the publisher would pick, with no second bump possible (AF3b's guarantee).
#[tokio::test]
async fn af3a_free_destination_reports_the_first_free_numbered_name() {
    let dir = tempfile::tempdir().unwrap();

    // A free name comes back as asked — nothing appended.
    let (path, name) = anchor_core::free_destination(dir.path(), "file.iso")
        .await
        .unwrap();
    assert_eq!(name, "file.iso");
    assert_eq!(path, dir.path().join("file.iso"));

    std::fs::write(dir.path().join("file.iso"), b"x").unwrap();
    let (_, name) = anchor_core::free_destination(dir.path(), "file.iso")
        .await
        .unwrap();
    assert_eq!(name, "file_2.iso");

    std::fs::write(dir.path().join("file_2.iso"), b"x").unwrap();
    let (_, name) = anchor_core::free_destination(dir.path(), "file.iso")
        .await
        .unwrap();
    assert_eq!(name, "file_3.iso");

    // Case-insensitive, so the answer matches Windows and default macOS volumes: this is why the
    // check and the publisher can never disagree about a name.
    std::fs::write(dir.path().join("FILE_3.ISO"), b"x").unwrap();
    let (_, name) = anchor_core::free_destination(dir.path(), "file.iso")
        .await
        .unwrap();
    assert_eq!(name, "file_4.iso");
}

/// AF3b: `rename` pins the checked name, so the name shown at add time is the published name.
#[tokio::test]
async fn af3b_rename_policy_publishes_the_checked_name() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("af3b.bin").size(SIZE).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    // Someone else's file already owns the plain name.
    std::fs::write(dir.path().join("af3b.bin"), b"someone else's bytes").unwrap();
    let (_, suggested) = anchor_core::free_destination(dir.path(), "af3b.bin")
        .await
        .unwrap();
    assert_eq!(suggested, "af3b_2.bin");

    // This is what the app sends: the checked name plus the policy.
    let job = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name(&suggested)
                .with_exists_policy(ExistsPolicy::Rename),
        )
        .await
        .unwrap();

    let snap = wait_terminal(&job).await;
    assert_eq!(snap.state, JobState::Completed, "{snap:?}");
    assert_eq!(
        snap.file_name, suggested,
        "the chosen name must be the published one"
    );
    verify_file(&dir.path().join(&suggested), SEED, SIZE).unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("af3b.bin")).unwrap(),
        b"someone else's bytes",
        "rename never touches the file that was already there"
    );
}

/// AF3c: a name taken between the check and publication is bumped, never clobbered. The
/// no-clobber loop is the last line of defence and stays, whatever the policy was.
#[tokio::test]
async fn af3c_a_name_taken_after_the_check_is_bumped_without_clobbering() {
    let srv = ChaosServer::start().await.unwrap();
    // Throttled, so there is a real window between "the name was free at add time" and
    // "publication is about to happen".
    let res = srv
        .file("af3c.bin")
        .size(SIZE)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let job = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("af3c.bin")
                .with_exists_policy(ExistsPolicy::Rename),
        )
        .await
        .unwrap();
    wait_for(&job, |s| s.downloaded > 0).await;

    // The race: the name is taken while the download is in flight.
    std::fs::write(dir.path().join("af3c.bin"), b"taken mid-flight").unwrap();

    let snap = wait_terminal(&job).await;
    assert_eq!(snap.state, JobState::Completed, "{snap:?}");
    assert_eq!(
        snap.file_name, "af3c_2.bin",
        "the published name must step aside for the file that appeared during the download"
    );
    assert_eq!(
        std::fs::read(dir.path().join("af3c.bin")).unwrap(),
        b"taken mid-flight",
        "nothing may overwrite a file that appeared after the check"
    );
    verify_file(&dir.path().join("af3c_2.bin"), SEED, SIZE).unwrap();
}

/// AF3d: the target is already complete at the probed size — the job is born `Completed` and the
/// destination is not written to at all (no part file, no body byte).
#[tokio::test]
async fn af3d_resume_adopts_an_already_complete_target() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("af3d.bin").size(SIZE).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    // First download: the file lands, then its job record goes away and the file stays.
    let first = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()))
        .await
        .unwrap();
    let first_snap = wait_terminal(&first).await;
    assert_eq!(first_snap.state, JobState::Completed, "{first_snap:?}");
    let name = first_snap.file_name.clone();
    engine.remove(&first_snap.id, false).await.unwrap();
    assert!(dir.path().join(&name).exists());
    assert!(engine.snapshot().await.unwrap().is_empty());

    let requests_before = res.stats().requests().len();

    // The add the dialog's third radio sends for a complete file.
    let adopted = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name(&name)
                .with_exists_policy(ExistsPolicy::Resume),
        )
        .await
        .unwrap();
    let snap = wait_for_state(&adopted, JobState::Completed).await;
    assert_eq!(snap.state, JobState::Completed, "{snap:?}");
    assert_eq!(snap.file_name, name);
    assert_eq!(
        snap.downloaded, SIZE,
        "every byte is accounted as already on disk"
    );
    assert!(
        parts_in(dir.path()).is_empty(),
        "adopting may not create a part file: {:?}",
        listing(dir.path())
    );
    // The job must not transfer anything: the only request after the add is the size check the
    // engine makes to learn the total. That check's body is thrown away by the client, so a byte
    // budget cannot express this — the number of requests can.
    let requests = res.stats().requests();
    assert_eq!(
        requests.len() - requests_before,
        1,
        "adopting must make one size check and no transfer: {:?}",
        &requests[requests_before..]
    );
    verify_file(&dir.path().join(&name), SEED, SIZE).unwrap();
}

/// AF3e: a target a persisted job owns resumes that job — the same job, the same part file, no
/// duplicate.
#[tokio::test]
async fn af3e_resume_hands_back_the_job_that_owns_the_target() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("af3e.bin")
        .size(SIZE)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let first = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_file_name("af3e.bin"))
        .await
        .unwrap();
    wait_for(&first, |s| s.downloaded > 0).await;
    first.pause().await.unwrap();
    wait_for_state(&first, JobState::Paused).await;
    let paused = first.snapshot().await.unwrap();
    let parts_before = parts_in(dir.path());
    assert_eq!(parts_before.len(), 1, "one part file, ours");

    // What the dialog's third radio sends.
    let again = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("af3e.bin")
                .with_exists_policy(ExistsPolicy::Resume),
        )
        .await
        .unwrap();

    assert_eq!(
        again.id(),
        paused.id,
        "resume must hand back the job that owns the target, not a second one"
    );
    let snap = wait_terminal(&again).await;
    assert_eq!(snap.state, JobState::Completed, "{snap:?}");
    assert_eq!(
        parts_in(dir.path()),
        Vec::<String>::new(),
        "no second part file may be created (and the first is consumed by publication)"
    );
    assert_eq!(
        engine.snapshot().await.unwrap().len(),
        1,
        "exactly one job exists"
    );
    verify_file(&dir.path().join("af3e.bin"), SEED, SIZE).unwrap();
}

/// AF3f: nothing to resume — a partial target no job of ours owns, and a size the link does not
/// match. A readable error, and nothing created or deleted.
#[tokio::test]
async fn af3f_resume_with_nothing_to_resume_errors_and_changes_nothing() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("af3f.bin").size(SIZE).seed(SEED).build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    std::fs::write(dir.path().join("af3f.bin"), b"someone's partial file").unwrap();
    let before = listing(dir.path());

    let err = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("af3f.bin")
                .with_exists_policy(ExistsPolicy::Resume),
        )
        .await
        .expect_err("there is nothing here to resume");

    assert!(
        matches!(err, DownloadError::NothingToResume(_)),
        "expected NothingToResume, got {err:?}"
    );
    assert_eq!(
        listing(dir.path()),
        before,
        "the error changed something on disk"
    );
    assert!(
        engine.snapshot().await.unwrap().is_empty(),
        "no job may be created when there is nothing to resume"
    );
}

/// AF3n (ADR-0020): a numbered name skips the target an unfinished download of ours has reserved.
/// The name is free on disk — the bytes are in `<job id>.anchor` until publication — so without the
/// reservation the duplicate would be handed the very name the first job is going to publish to.
#[tokio::test]
async fn af3n_a_numbered_name_skips_a_target_one_of_our_downloads_has_reserved() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("af3n.bin")
        .size(SIZE)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    let first = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_file_name("af3n.bin"))
        .await
        .unwrap();
    wait_for(&first, |s| s.downloaded > 0).await;
    first.pause().await.unwrap();
    wait_for_state(&first, JobState::Paused).await;

    // Nothing at the final name: the disk alone knows nothing about the reservation.
    assert!(!dir.path().join("af3n.bin").exists());
    let (_, plain) = anchor_core::free_destination(dir.path(), "af3n.bin")
        .await
        .unwrap();
    assert_eq!(plain, "af3n.bin");

    let reserved = engine.unfinished_targets(dir.path()).await;
    assert_eq!(reserved, vec!["af3n.bin".to_string()]);
    let (_, suggested) = anchor_core::free_destination_avoiding(dir.path(), "af3n.bin", &reserved)
        .await
        .unwrap();
    assert_eq!(
        suggested, "af3n_2.bin",
        "the duplicate must step aside for the name the first job will publish to"
    );

    // What the dialog sends for the numbered-name radio, and the policy that backs it.
    let duplicate = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name(&suggested)
                .with_exists_policy(ExistsPolicy::Rename),
        )
        .await
        .unwrap();
    assert_ne!(duplicate.id(), first.id(), "the duplicate is a second job");
    let dup_snap = wait_terminal(&duplicate).await;
    assert_eq!(dup_snap.state, JobState::Completed, "{dup_snap:?}");
    assert_eq!(
        dup_snap.file_name, "af3n_2.bin",
        "rename keeps the name the check resolved, with no second bump"
    );

    // The first download still owns its own name and completes into it.
    first.resume().await.unwrap();
    let first_snap = wait_terminal(&first).await;
    assert_eq!(first_snap.state, JobState::Completed, "{first_snap:?}");
    assert_eq!(first_snap.file_name, "af3n.bin");
    verify_file(&dir.path().join("af3n.bin"), SEED, SIZE).unwrap();
    verify_file(&dir.path().join("af3n_2.bin"), SEED, SIZE).unwrap();
}

/// AF3g: `overwrite` clears the existing target and the part file of the job that owned it, then
/// publishes under the original name.
#[tokio::test]
async fn af3g_overwrite_replaces_the_target_and_the_previous_attempt() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("af3g.bin")
        .size(SIZE)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    // An earlier attempt of ours (a paused job with a part file) ...
    let old = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_file_name("af3g.bin"))
        .await
        .unwrap();
    wait_for(&old, |s| s.downloaded > 0).await;
    old.pause().await.unwrap();
    wait_for_state(&old, JobState::Paused).await;
    let old_id = old.id().to_string();
    // ... plus junk sitting at the target name.
    std::fs::write(
        dir.path().join("af3g.bin"),
        b"junk the user asked to replace",
    )
    .unwrap();

    let new_job = engine
        .enqueue(
            DownloadRequest::new(res.url(), dir.path())
                .with_file_name("af3g.bin")
                .with_exists_policy(ExistsPolicy::Overwrite),
        )
        .await
        .unwrap();
    assert_ne!(new_job.id(), old_id, "overwrite starts a fresh job");

    let snap = wait_terminal(&new_job).await;
    assert_eq!(snap.state, JobState::Completed, "{snap:?}");
    assert_eq!(
        snap.file_name, "af3g.bin",
        "the original name is used, not a bump"
    );
    verify_file(&dir.path().join("af3g.bin"), SEED, SIZE).unwrap();
    assert_eq!(
        parts_in(dir.path()),
        Vec::<String>::new(),
        "the previous attempt's part file must be gone: {:?}",
        listing(dir.path())
    );
    assert!(
        engine.job(&old_id).await.is_err(),
        "the previous attempt must no longer exist"
    );
    assert_eq!(engine.snapshot().await.unwrap().len(), 1);
}

/// The check the dialog consults and the policy the engine applies agree — same function, so the
/// dialog can never offer a resume the engine would refuse.
#[tokio::test]
async fn the_check_and_the_policy_agree_on_what_is_resumable() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("agree.bin")
        .size(SIZE)
        .seed(SEED)
        .per_conn_rate(MIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let engine = engine(data.path()).await;

    // Nothing on disk: no job owns the name.
    assert!(
        engine
            .resumable_job_for(dir.path(), "agree.bin")
            .await
            .is_none()
    );

    let job = engine
        .enqueue(DownloadRequest::new(res.url(), dir.path()).with_file_name("agree.bin"))
        .await
        .unwrap();
    wait_for(&job, |s| s.downloaded > 0).await;
    job.pause().await.unwrap();
    wait_for_state(&job, JobState::Paused).await;

    // The paused job owns the target, so the check offers it and the policy finds the same one.
    assert_eq!(
        engine
            .resumable_job_for(dir.path(), "agree.bin")
            .await
            .as_deref(),
        Some(job.id())
    );

    // A completed job is not resume material.
    job.resume().await.unwrap();
    wait_terminal(&job).await;
    assert!(
        engine
            .resumable_job_for(dir.path(), "agree.bin")
            .await
            .is_none(),
        "a finished job is not something to resume"
    );
}
