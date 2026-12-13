//! Dialog-time file adoption, live part-file relocation, and declared-size adoption.

use std::path::{Path, PathBuf};

use crate::store::StoredSegment;
use crate::{AdoptRequest, DownloadError, JobState};

use super::Actor;

impl Actor {
    /// Adopt for a job outside a download pass — paused, queued, or about to start. Nothing holds
    /// the part file here, so the move is a plain rename or copy (P-37).
    pub(super) async fn adopt_idle(&mut self, req: AdoptRequest) -> Result<(), DownloadError> {
        if matches!(self.job.state, JobState::Completed | JobState::Cancelled) {
            // There is nothing left to move or rename: the published file already carries the
            // name Start will show, and the dialog is about to open its progress window.
            return Ok(());
        }
        let part_path = part_path_for(&req.dest_dir, &self.job.id);
        if part_path != self.job.part_path {
            // A job that was added paused has a row but no part file yet: the first write
            // creates it in the new folder, so there is nothing to move.
            match tokio::fs::metadata(&self.job.part_path).await {
                Ok(_) => {
                    let ranges: Vec<(u64, u64)> = self
                        .job
                        .segments
                        .iter()
                        .filter(|s| s.done > 0)
                        .map(|s| (s.start, s.start.saturating_add(s.done)))
                        .collect();
                    crate::relocate::relocate_part(
                        &self.job.part_path,
                        &part_path,
                        self.job.total_len,
                        &ranges,
                    )
                    .await?;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(DownloadError::from_io(e)),
            }
        }
        self.apply_location(req, part_path)?;
        self.publish();
        Ok(())
    }

    /// Applies the dialog's choice to the row and the store. The bytes must already be at
    /// `part_path`; the in-memory job follows whatever the store managed to write, so a store
    /// hiccup never leaves the actor pointing at a file that is no longer there.
    pub(super) fn apply_location(
        &mut self,
        req: AdoptRequest,
        part_path: PathBuf,
    ) -> Result<(), DownloadError> {
        // Start means the dialog is done: no more budget, full speed from here.
        self.dialog_cap = None;
        self.job.dest_dir = req.dest_dir;
        self.job.file_name = req.file_name;
        self.job.part_path = part_path;
        self.job.checksum = req.checksum;
        self.store.set_location(
            &self.job.id,
            &self.job.dest_dir,
            &self.job.part_path,
            &self.job.file_name,
            self.job.checksum.clone(),
        )
    }

    /// A job created without a size (the file-info dialog's thin facts, or a first response that
    /// declared none) learns the declared total from the source later — the transfer's own
    /// response, a refresh probe, or a resume probe. The bytes on disk bound what it may claim:
    /// a total smaller than them is a different file, and the part file is grown to the declared
    /// length before the size is saved, so neither a crash nor a full volume leaves a total the
    /// file cannot back (I2, I5, P-37).
    pub(super) async fn adopt_declared_total(&mut self, total: u64) -> Result<(), DownloadError> {
        let done = self.downloaded();
        if total < done {
            return Err(DownloadError::RefreshRejected("size mismatch".into()));
        }
        if done > 0 {
            let len = tokio::fs::metadata(&self.job.part_path)
                .await
                .map_err(DownloadError::from_io)?
                .len();
            // Writes past the last checkpoint are valid (the table trusts `done` only), and a
            // previous attempt may have grown the file before dying before saving the size.
            // Losing bytes, or a file larger than the declared total, is a different file.
            if len < done || len > total {
                return Err(DownloadError::RefreshRejected(
                    "the part file does not match its checkpoint".into(),
                ));
            }
            let file = tokio::fs::OpenOptions::new()
                .write(true)
                .open(&self.job.part_path)
                .await
                .map_err(DownloadError::from_io)?;
            // ADR-0097: the part file keeps its declared shape without claiming the volume.
            if let Err(e) = crate::sparse::mark_sparse(&file) {
                tracing::debug!(
                    path = %self.job.part_path.display(),
                    error = %e,
                    "could not mark the part file sparse; it will be allocated as written"
                );
            }
            file.set_len(total).await.map_err(DownloadError::from_io)?;
            file.sync_all().await.map_err(DownloadError::from_io)?;
        }
        self.job.total_len = Some(total);
        // The unknown-length placeholder does not tile [0, total), so the table becomes one
        // segment carrying the bytes this job has already written.
        self.job.segments = if total == 0 {
            Vec::new()
        } else {
            vec![StoredSegment::from_row(0, total - 1, done)]
        };
        Ok(())
    }

    /// Saves a total [`Self::adopt_declared_total`] put in memory. Disk first: the store only
    /// hears about a size once the part file can carry it.
    pub(super) fn persist_adopted_total(&mut self) -> Result<(), DownloadError> {
        self.store_plan(self.job.segments.clone())?;
        self.store
            .set_source_facts(&self.job.id, self.job.total_len, self.job.accepts_ranges)
    }
}

/// The part file's name is the job id, so every folder a job moves to names it the same way.
pub(super) fn part_path_for(dest_dir: &Path, id: &str) -> PathBuf {
    dest_dir.join(format!("{id}.anchor"))
}
