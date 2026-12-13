//! Moving a job's part file to the folder the user chose, without spending the link again (P-37).
//!
//! The part file is pre-sized to the file's declared length, so a plain copy would write every
//! hole in it. Only the ranges that hold bytes are copied, and the destination is marked sparse
//! and pre-sized the same way (ADR-0097), so the holes stay free on the new volume too. A move
//! on the same volume is a rename: instant, whatever the file's size.
//!
//! The caller closes its own handle first. Windows will not rename a file that another handle
//! still has open, and the copy path wants a quiet file too; both callers reopen afterwards, the
//! writer inside its task and the transfer loop that owns a live first response.

use std::path::Path;

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};

use crate::DownloadError;

/// Bytes copied between the old and the new part file per read.
const COPY_CHUNK: usize = 256 * 1024;

/// Moves `old` to `new`, creating the new folder. `ranges` are the `[start, end)` ranges that
/// hold bytes (sorted, non-overlapping); everything outside them is a hole and carries no
/// information.
///
/// `total` is the declared length, used to pre-size the new file exactly as the original was;
/// `None` (a server that never declared a length) leaves the copy to grow with the bytes.
pub(crate) async fn relocate_part(
    old: &Path,
    new: &Path,
    total: Option<u64>,
    ranges: &[(u64, u64)],
) -> Result<(), DownloadError> {
    if old == new {
        return Ok(());
    }
    if let Some(parent) = new.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(DownloadError::from_io)?;
    }
    // A part file is named after the job id, so one already at the new path is this job's own
    // leftover (an earlier attempt that failed after the move started) and stale by definition.
    // This relies on that naming: a caller that points `new` at a user-visible name would delete
    // someone's file here.
    match tokio::fs::remove_file(new).await {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(DownloadError::from_io(e)),
    }
    match tokio::fs::rename(old, new).await {
        Ok(()) => Ok(()),
        // Not a same-volume move (or a policy blocked it): copy what has arrived instead.
        Err(_) => copy_part(old, new, total, ranges).await,
    }
}

async fn copy_part(
    old: &Path,
    new: &Path,
    total: Option<u64>,
    ranges: &[(u64, u64)],
) -> Result<(), DownloadError> {
    let res = copy_part_inner(old, new, total, ranges).await;
    if res.is_err() {
        // Half a file is worse than none: the caller reopens the original and keeps writing.
        let _ = tokio::fs::remove_file(new).await;
    }
    res
}

async fn copy_part_inner(
    old: &Path,
    new: &Path,
    total: Option<u64>,
    ranges: &[(u64, u64)],
) -> Result<(), DownloadError> {
    let mut src = tokio::fs::File::open(old)
        .await
        .map_err(DownloadError::from_io)?;
    let mut dst = tokio::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(new)
        .await
        .map_err(DownloadError::from_io)?;
    if let Err(e) = crate::sparse::mark_sparse(&dst) {
        tracing::debug!(
            path = %new.display(),
            error = %e,
            "could not mark the moved part file sparse; it will be allocated as written"
        );
    }
    if let Some(total) = total {
        // A shape, not a claim on the new volume (ADR-0097). A filesystem without sparse
        // support reserves the length here, exactly as the old copy did.
        dst.set_len(total).await.map_err(DownloadError::from_io)?;
    }

    let mut buf = vec![0u8; COPY_CHUNK];
    for &(start, end) in ranges {
        let mut left = end.saturating_sub(start);
        if left == 0 {
            continue;
        }
        src.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(DownloadError::from_io)?;
        dst.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(DownloadError::from_io)?;
        while left > 0 {
            let want = COPY_CHUNK.min(left as usize);
            let read = src
                .read(&mut buf[..want])
                .await
                .map_err(DownloadError::from_io)?;
            if read == 0 {
                break;
            }
            dst.write_all(&buf[..read])
                .await
                .map_err(DownloadError::from_io)?;
            left -= read as u64;
        }
    }
    dst.flush().await.map_err(DownloadError::from_io)?;
    // I2 again: the moved bytes are durable before the old copy goes away.
    dst.sync_all().await.map_err(DownloadError::from_io)?;
    drop(dst);
    drop(src);
    // The copy is complete and durable. A source that cannot be deleted (still held by another
    // process) leaves a stray file but not a failed move: throwing the good copy away would lose
    // the user's folder choice for nothing.
    if let Err(e) = tokio::fs::remove_file(old).await {
        tracing::warn!("moved part file, but could not remove the old copy: {e}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Seek, SeekFrom, Write};

    use fs4::FileExt;
    use tempfile::tempdir;

    use super::copy_part;

    /// ADR-0097: the copy carries the ranges that hold bytes and leaves everything else a hole,
    /// so an early folder change moves what exists rather than the whole declared length.
    #[tokio::test]
    async fn a_copy_carries_only_the_written_ranges() {
        let dir = tempdir().unwrap();
        let old = dir.path().join("old.anchor");
        let new = dir.path().join("new.anchor");
        let total = 4 * 1024 * 1024u64;
        let block = 4096u64;

        {
            let mut src = std::fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&old)
                .unwrap();
            src.set_len(total).unwrap();
            src.seek(SeekFrom::Start(0)).unwrap();
            src.write_all(&[b'A'; 4096]).unwrap();
            src.seek(SeekFrom::Start(2 * 1024 * 1024)).unwrap();
            src.write_all(&[b'B'; 4096]).unwrap();
            src.sync_all().unwrap();
        }

        let ranges = vec![(0, block), (2 * 1024 * 1024, 2 * 1024 * 1024 + block)];
        copy_part(&old, &new, Some(total), &ranges).await.unwrap();
        assert!(!old.exists(), "the source is removed after a durable copy");

        let mut dst = std::fs::File::open(&new).unwrap();
        assert_eq!(dst.metadata().unwrap().len(), total, "the shape is kept");
        let mut buf = [0u8; 4096];
        dst.read_exact(&mut buf).unwrap();
        assert_eq!(buf, [b'A'; 4096]);
        dst.seek(SeekFrom::Start(2 * 1024 * 1024)).unwrap();
        dst.read_exact(&mut buf).unwrap();
        assert_eq!(buf, [b'B'; 4096]);
        dst.seek(SeekFrom::Start(1024 * 1024)).unwrap();
        dst.read_exact(&mut buf).unwrap();
        assert_eq!(buf, [0u8; 4096], "the gap reads as zeros");
        let allocated = dst.allocated_size().unwrap();
        assert!(
            allocated < 1024 * 1024,
            "the copy must not allocate the holes: {allocated} bytes for {total}"
        );
    }
}
