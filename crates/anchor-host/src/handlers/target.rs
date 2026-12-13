//! The `check_target` action: the read-only half of the file-exists policy and the disk
//! preflight (ADR-0018, step 7).
//!
//! It answers the dialog's questions — does the target exist, how big is it, what name would a
//! duplicate get, is there a job that already owns it, how much room is left on the volume — and
//! it creates, deletes and touches nothing. The three mutations live in `Action::AddJob`'s
//! `exists_policy`, so every write stays on one side of the wire.

use std::path::Path;

use anchor_proto::{Response, ResponseData, TargetCheckDto};

use super::Dispatch;
use super::settings::persisted_default_dir;
use crate::HostConfig;

pub(crate) async fn check_target(
    d: &Dispatch<'_>,
    dest_dir: &Option<String>,
    file_name: &str,
    job_id: &Option<String>,
) -> Response {
    let Dispatch { id, engine, .. } = *d;

    // Same destination fallback as `add_job`, so the answer describes the folder the add will
    // really use.
    let out_dir = match dest_dir {
        Some(d) if !d.trim().is_empty() => std::path::PathBuf::from(d),
        _ => match persisted_default_dir(engine).await {
            Some(dir) => std::path::PathBuf::from(dir),
            None => HostConfig::default_download_dir(),
        },
    };

    let target = out_dir.join(file_name);
    let meta = tokio::fs::metadata(&target).await.ok();
    let exists = meta.is_some();
    let existing_size = meta.as_ref().map(|m| m.len());

    // The name a duplicate would get. Reuses the publisher's own rule, so the dialog shows the
    // name that will actually be published (AF3b). A destination that does not exist yet has no
    // taken names, and `free_destination` cannot read it — the name stays as asked. Unfinished
    // downloads of ours reserve their target names even though nothing is on disk yet, so the
    // walk skips them too (ADR-0020, AF3n).
    let suggested_name = if out_dir.is_dir() {
        let reserved = engine.unfinished_targets(&out_dir).await;
        match anchor_core::free_destination_avoiding(&out_dir, file_name, &reserved).await {
            Ok((_, name)) => name,
            Err(_) => file_name.to_string(),
        }
    } else {
        file_name.to_string()
    };

    let resumable_job_id = engine.resumable_job_for(&out_dir, file_name).await;
    let free_space = available_space(&out_dir);
    // ADR-0097: the warning compares free space with what the job has not yet taken, not with
    // the whole declared length. `allocated` is the part file's real holding on the volume —
    // only the written ranges when the file is sparse, the reserved length when it is not, and
    // zero for a folder the job has not moved to yet. Then the bytes the dialog-time transfer
    // already wrote cancel out of both sides, and a reserved file never warns about itself.
    let part_remaining = match job_id {
        Some(id) => remaining_for_declared_total(engine, id, &out_dir).await,
        None => None,
    };
    let resumable_remaining = match &resumable_job_id {
        Some(id) => remaining_for_declared_total(engine, id, &out_dir).await,
        None => None,
    };

    tracing::info!(
        "IPC CheckTarget: dest='{}', file='{file_name}', exists={exists}, size={existing_size:?}, \
         suggested='{suggested_name}', resumable={resumable_job_id:?}, job={job_id:?}, \
         free_space={free_space:?}, part_remaining={part_remaining:?}, \
         resumable_remaining={resumable_remaining:?}",
        out_dir.display()
    );

    Response::ok(
        id,
        ResponseData::TargetCheck {
            result: TargetCheckDto {
                dest_dir: out_dir.to_string_lossy().into_owned(),
                file_name: file_name.to_string(),
                exists,
                existing_size,
                suggested_name,
                resumable_job_id,
                free_space,
                part_remaining,
                resumable_remaining,
            },
        },
    )
}

/// `total - allocated` for a job's part file in `dest_dir` (ADR-0097). `None` when the job has
/// no declared total; a part file that cannot be read counts as zero allocated, which is the
/// conservative answer (the whole declared length is still to be written there).
async fn remaining_for_declared_total(
    engine: &anchor_core::Engine,
    job_id: &str,
    dest_dir: &Path,
) -> Option<u64> {
    let handle = engine.job(job_id).await.ok()?;
    let total = handle.snapshot().await.ok()?.total?;
    let part = dest_dir.join(format!("{job_id}.anchor"));
    let allocated = allocated_bytes(&part).await.unwrap_or(0);
    Some(total.saturating_sub(allocated))
}

/// Real bytes the file holds on its volume (`fs4`: `AllocationSize` on Windows, `st_blocks` on
/// Unix). `None` when it does not exist or cannot be read.
async fn allocated_bytes(path: &Path) -> Option<u64> {
    let file = tokio::fs::File::open(path).await.ok()?;
    let file = file.into_std().await;
    fs4::FileExt::allocated_size(&file).ok()
}

/// Free bytes on the volume holding `dir` (ADR-0018 decision 4).
///
/// One implementation for Linux, macOS and Windows: `fs4` is `statvfs`/`statfs` on Unix and
/// `GetDiskFreeSpaceExW` on Windows, with no `cfg` and no `unsafe` in this workspace. The walk up
/// to the nearest existing ancestor is what makes it work for a destination folder the user has
/// not created yet: a volume cannot be queried through a path that does not resolve. `None` when
/// nothing on the way up exists or the volume cannot be queried — the caller then sends no warning
/// at all, and a full volume still fails as `Failed(Disk)`.
fn available_space(dir: &Path) -> Option<u64> {
    let mut probe = Some(dir);
    while let Some(path) = probe {
        if path.exists() {
            return fs4::available_space(path).ok();
        }
        probe = path.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::available_space;

    #[test]
    fn reports_the_volume_of_an_existing_directory() {
        let dir = std::env::temp_dir();
        let free = available_space(&dir);
        assert!(
            free.is_some_and(|bytes| bytes > 0),
            "expected a readable free-space figure for {}",
            dir.display()
        );
    }

    #[test]
    fn walks_up_to_the_nearest_existing_ancestor() {
        // A folder that does not exist yet must still find its volume (the Add dialog is happy to
        // point at a folder it will create on the first byte).
        let missing = std::env::temp_dir()
            .join("anchor-does-not-exist-af5")
            .join("nested");
        let free = available_space(&missing);
        assert!(
            free.is_some(),
            "expected the volume of {}",
            missing.display()
        );
    }
}
