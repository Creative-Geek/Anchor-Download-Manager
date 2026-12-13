//! Part-file preparation, checksum verification, and atomic final publication.

use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;

use crate::segments::{ConnectionState, SegState};
use crate::store::StoredSegment;
use crate::{DownloadError, FailKind, JobState, free_destination};

use super::{Actor, initial_segments, now};

impl Actor {
    /// Makes sure the part file exists at its full length. If committed progress exists but
    /// the file is missing or the wrong length, restart from byte 0 and say so (plan 4.6).
    pub(super) async fn ensure_part(&mut self) -> Result<(), DownloadError> {
        if self.downloaded() > 0 {
            let len = tokio::fs::metadata(&self.job.part_path)
                .await
                .ok()
                .map(|m| m.len());
            // Damage is a file that cannot back the bytes this job claims, not one that is
            // shorter than a total it learned later: a thin handoff adopts the size from the
            // transfer's own response, so the file is still growing towards it. The same rule
            // `adopt_declared_total` applies — cheaper to keep them saying the same thing.
            let done = self.downloaded();
            let damaged = match (len, self.job.total_len) {
                (None, _) => true,
                (Some(actual), Some(total)) => actual < done || actual > total,
                (Some(actual), None) => actual < done,
            };
            if damaged {
                self.job.state_detail =
                    Some("part file was missing or damaged; restarted from byte 0".into());
                self.reset_segments().await?;
                self.publish();
            }
        }
        // The part file must exist before a worker writes at an offset, and a job whose server
        // declared no length never learns a size to set it to. Create it either way; only a
        // declared total is pre-sized.
        let file = tokio::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.job.part_path)
            .await
            .map_err(|e| DownloadError::Io(e.to_string()))?;
        if let Some(total) = self.job.total_len {
            // ADR-0097: the declared length is a shape, not a claim on the volume. Marking the
            // file sparse before the extension keeps every unwritten range free; a volume
            // without sparse support keeps the old reservation and the preflight still reads
            // the real allocated size.
            if let Err(e) = crate::sparse::mark_sparse(&file) {
                tracing::debug!(
                    path = %self.job.part_path.display(),
                    error = %e,
                    "could not mark the part file sparse; it will be allocated as written"
                );
            }
            file.set_len(total).await.map_err(DownloadError::from_io)?;
        }
        Ok(())
    }

    pub(super) async fn reset_segments(&mut self) -> Result<(), DownloadError> {
        self.job.segments = initial_segments(self.job.total_len);
        self.job.connections.clear();
        self.checkpoint_since = 0;
        // A zero-progress plan is safe to save without a flush (ADR-0098).
        self.store_plan(self.job.segments.clone())
    }

    pub(super) async fn publish_final(&mut self) -> Result<(), DownloadError> {
        if self.stopped() {
            return Ok(());
        }
        for s in &mut self.job.segments {
            s.state = SegState::Complete;
        }
        for c in &mut self.job.connections {
            c.state = ConnectionState::Completed;
        }
        self.fsync_checkpoint().await?;
        if self.is_hls_job() {
            let _ =
                crate::hls::maybe_remux_ts_to_mp4(&self.job.part_path, &self.job.file_name).await;
            let final_len = tokio::fs::metadata(&self.job.part_path)
                .await
                .map(|m| m.len())
                .unwrap_or_else(|_| self.downloaded());
            self.job.total_len = Some(final_len);
            self.hls_estimated_total = Some(final_len);
            self.hls_downloaded_duration_secs = self.hls_duration_secs;
            self.job.segments = if final_len == 0 {
                Vec::new()
            } else {
                vec![StoredSegment::from_row(0, final_len - 1, final_len)]
            };
            let _ = self.store_plan(self.job.segments.clone());
            let _ = self.store.set_source_facts(
                &self.job.id,
                self.job.total_len,
                self.job.accepts_ranges,
            );
        }

        // Invariant I4 / U3b: verify checksum if specified before publishing
        if let Some((algo, expected_hex)) = self.job.checksum.clone() {
            self.set_state(JobState::Verifying, Some("verifying checksum".into()));
            self.publish();
            let actual_hex = self.compute_checksum(&algo).await?;
            if !actual_hex.eq_ignore_ascii_case(&expected_hex) {
                self.set_state(
                    JobState::Failed(FailKind::ChecksumMismatch),
                    Some("checksum mismatch".into()),
                );
                self.publish();
                let err = DownloadError::ChecksumMismatch {
                    expected: expected_hex.clone(),
                    computed: actual_hex,
                };
                self.finish_all(Err(err.clone()));
                return Err(err);
            }
        }

        // `hard_link` refuses to clobber, so the link itself is the reservation. Two jobs
        // publishing concurrently (R10) can both compute the same free name before either
        // links; the loser retries with the next free name instead of failing.
        let (_dest, name) = loop {
            let candidate = free_destination(&self.job.dest_dir, &self.job.file_name).await?;
            match tokio::fs::hard_link(&self.job.part_path, &candidate.0).await {
                Ok(()) => break candidate,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(DownloadError::from_io(e)),
            }
        };
        // Final name exists now. Crash here = R9 window: startup reconciles it.
        tokio::fs::remove_file(&self.job.part_path)
            .await
            .map_err(DownloadError::from_io)?;
        self.job.file_name = name;

        #[cfg(feature = "failpoints")]
        fail::fail_point!("after_rename_before_db");

        self.set_state_completed();
        let _ = self.store.delete_request_context(&self.job.id);
        self.headers
            .retain(|(k, _)| k.eq_ignore_ascii_case("referer"));
        self.job
            .headers
            .retain(|(k, _)| k.eq_ignore_ascii_case("referer"));
        self.publish();
        self.finish_all(Ok(self.completed()));
        Ok(())
    }

    async fn compute_checksum(&self, algo: &str) -> Result<String, DownloadError> {
        if algo.eq_ignore_ascii_case("sha256") {
            let mut file = tokio::fs::File::open(&self.job.part_path)
                .await
                .map_err(|e| DownloadError::Io(e.to_string()))?;
            let mut hasher = Sha256::new();
            let mut buf = [0u8; 64 * 1024];
            loop {
                let n = file
                    .read(&mut buf)
                    .await
                    .map_err(|e| DownloadError::Io(e.to_string()))?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            Ok(format!("{:x}", hasher.finalize()))
        } else {
            Err(DownloadError::Io(format!(
                "unsupported checksum algorithm: {algo}"
            )))
        }
    }

    fn set_state_completed(&mut self) {
        tracing::info!(
            "Job {} COMPLETED: {} bytes downloaded to {}",
            self.job.id,
            self.downloaded(),
            self.job.dest_dir.join(&self.job.file_name).display()
        );
        if self.job.started_at.is_none() {
            self.job.started_at = Some(self.job.created_at);
        }
        if self.job.completed_at.is_none() {
            self.job.completed_at = Some(now());
        }
        self.job.state = JobState::Completed;
        let _ = self
            .store
            .set_activity(&self.job.id, self.job.last_activated, self.job.started_at);
        let _ = self.store.set_state(
            &self.job.id,
            JobState::Completed,
            None,
            self.job.completed_at,
        );
    }
}
