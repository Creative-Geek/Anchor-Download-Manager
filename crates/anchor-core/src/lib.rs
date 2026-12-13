//! Anchor Download Manager's engine: the segmented job engine the app runs, and the one-shot
//! path the headless CLI takes when it is given no data folder.
//!
//! A job is probed once, planned into segments, streamed by one transfer loop whatever shape it
//! started in (ADR-0058), checkpointed only after the part file has been fsynced, and published
//! at its destination. Progress counts bytes only after the write returns. The one-shot path
//! shares the probe, the error classification and the rate meter but keeps no job record: it
//! writes a `.anchor` file beside the target and hard-links it into place.

mod conns;
mod engine;
mod error;
pub mod filename;
pub mod hls;
mod job;
pub mod limiter;
mod rate;
mod relocate;
mod request;
pub mod segments;
mod sparse;
mod state;
mod store;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE,
    RANGE,
};
use reqwest::{Client, StatusCode};
use tokio::io::AsyncWriteExt;
use tokio::sync::watch;
use url::Url;

pub use engine::Engine;
pub(crate) use engine::active_job_count;
pub use engine::read_persisted_setting;
pub use error::DownloadError;
pub(crate) use error::{backoff, classify_status, ensure_supported_scheme, redact};
pub use filename::{free_destination, free_destination_avoiding};
pub use request::{
    AdoptRequest, Completed, DownloadRequest, ExistsPolicy, Probe, RefreshRequest,
    SourceHistoryEntry,
};

/// Progress callback payload. `total` is `None` when the server did not declare a length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub downloaded: u64,
    pub total: Option<u64>,
}

pub type ProgressFn = Arc<dyn Fn(Progress) + Send + Sync>;

/// Bytes between progress callbacks. Small enough to look smooth, large enough that the
/// callback is not on the hot path for every socket read.
pub(crate) const PROGRESS_STEP: u64 = 256 * 1024;

/// The floor for progress callbacks: an active pass reports at least this often, so a slow or
/// stalled download cannot be mistaken for a dead one (ADR-0051). Only a running pass emits it:
/// no timer exists between passes, for a paused job, or for one that never started.
pub(crate) const PROGRESS_HEARTBEAT: Duration = Duration::from_secs(1);

/// Job lifecycle as the UI and the tests see it (plan 4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobState {
    Queued,
    Probing,
    Downloading,
    Pausing,
    Paused,
    /// Completion checksum is being computed (plan 4.10).
    Verifying,
    /// A resume cannot continue as it is; the bytes are kept and the transfer waits for the
    /// user's yes/no. Two prompts share this state and the job's `state_detail` names which: the
    /// server answered a resume with the whole file, or its `Last-Modified` changed. Yes resets
    /// the plan and starts from byte 0 in both; No leaves the job stopped with its bytes.
    NeedsRestart,
    Completed,
    Failed(FailKind),
    Cancelled,
}

impl JobState {
    /// Whether a transfer-rate figure is meaningful in this state. Keep the
    /// Transfer rate live only while the transfer can move; a paused, queued or finished job
    /// reads zero rather than freezing on its last figure (ADR-0060, ADR-0117).
    pub fn reports_speed(&self) -> bool {
        matches!(
            self,
            JobState::Downloading | JobState::Probing | JobState::Verifying
        )
    }
}

/// Why a job failed, without the transport-specific detail (which lives in the snapshot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailKind {
    Network,
    /// Out of space or a write the filesystem rejected (plan 4.5: `Failed(DiskFull)`).
    Disk,
    Http(u16),
    /// The bytes behind the URL changed while the job was in flight (I5).
    SourceChanged,
    /// Could not read or write the part file.
    Io,
    /// Completion checksum does not match expected (I4).
    ChecksumMismatch,
}

/// `state_detail` for `NeedsRestart` when a resume was answered with the whole file: the server
/// does not support ranges.
pub const RESTART_DETAIL_RESUME_UNSUPPORTED: &str =
    "the server does not support resuming this download";

/// `state_detail` for `NeedsRestart` when the reply's `Last-Modified` differs from the one the
/// job recorded. The sentence is the prompt question itself.
pub const RESTART_DETAIL_LAST_MODIFIED: &str = "The file last modified date has been changed on the server. Would you like to download this file from the beginning?";

/// `notice` code for the informational box shown after collapsing to a single stream. A
/// split-seam mismatch keeps the bytes already downloaded and carries the rest of the file over
/// one connection; the client tells the user once. Runtime only, never stored.
pub const NOTICE_SINGLE_STREAM: &str = "single_stream";

/// `notice` code for the restart announcement: the job restarted from the beginning after the
/// user accepted the corruption restart prompt. Shown only when a restart actually happens.
pub const NOTICE_FROM_BEGINNING: &str = "from_beginning";

/// `state_detail` for `NeedsRestart` when the 64-byte resume-seam check failed three times: the
/// server did not reproduce the bytes already stored.
pub const RESTART_DETAIL_CORRUPTION: &str = "Cannot download this file, maybe this server doesn't support download resume. Would you like to download the file from the beginning?";

/// Bytes of a resumed piece re-requested and compared with the bytes already stored, before the
/// reply is written.
pub(crate) const SEAM_CHECK_BYTES: u64 = 64;

/// Job priority for queue scheduling (plan 4.9: FIFO within priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub enum Priority {
    Low = 0,
    #[default]
    Normal = 1,
    High = 2,
}

/// An immutable view of one job, cheap to clone and to read at the UI's ~10 Hz (plan 3.3).
#[derive(Debug, Clone, PartialEq)]
pub struct JobSnapshot {
    pub id: String,
    pub state: JobState,
    /// The address the transfer is currently using (the redirect target once it is known).
    pub url: String,
    /// The address the user added, before any redirect. Kept for the original-address fallback and
    /// for entries written before ADR-0145; duplicate lookup keys on the address the handoff
    /// resolved to (the transfer address), or on this one when no redirect was reported.
    pub original_url: String,
    pub dest_dir: PathBuf,
    pub file_name: String,
    /// A name the server sent in `Content-Disposition` that differs from `file_name`, while the
    /// transfer is still running. The GUI asks the late-name confirmation prompt in the download
    /// dialog and adopts it through `adopt`; `None` after the choice is applied or for jobs whose
    /// name was settled before they started.
    pub server_file_name: Option<String>,
    /// Part file currently being written, if any.
    pub part_path: Option<PathBuf>,
    pub downloaded: u64,
    pub total: Option<u64>,
    /// Runtime estimated total byte size for segmented/HLS streams while total byte size is
    /// still unknown.
    pub estimated_total: Option<u64>,
    /// Total stream duration in seconds (for `.m3u8` playlists with `#EXTINF` durations).
    pub duration_secs: Option<f64>,
    /// Completed stream duration in seconds so far (for duration-based progress).
    pub downloaded_duration_secs: Option<f64>,
    /// The engine's transfer-rate figure in bytes per second, read at the moment this snapshot was
    /// served (ADR-0039): written bytes averaged over a few seconds, zero after a silence. Clients
    /// show it as it is; nothing derives a second opinion from `downloaded`.
    pub speed: u64,
    /// Configured per-job speed limit in bytes per second, if any (plan 4.9).
    pub speed_limit: Option<u64>,
    /// Job priority for queue scheduling (plan 4.9).
    pub priority: Priority,
    /// Unix timestamp (seconds) when the job was created.
    pub created_at: i64,
    /// Unix timestamp (seconds) of the last attempt to start or resume the job.
    pub last_activated: i64,
    /// Unix timestamp (seconds) when the job first started transferring, if it has.
    pub started_at: Option<i64>,
    /// Unix timestamp (seconds) when the job completed, if it did.
    pub completed_at: Option<i64>,
    /// Human-readable explanation for the current state (a stopped job's sentence, failure text).
    pub detail: Option<String>,
    /// A one-shot informational notice for the UI: a code such as `"single_stream"`, set after a
    /// seam mismatch collapsed the download to one connection. `None` for every ordinary job.
    /// Runtime only — never written to the store.
    pub notice: Option<String>,
    /// Bucketed HTTP `Referer` captured with the job, if the browser sent one.
    pub referer: Option<String>,
    /// The page the download was started from, when the browser knew it.
    pub origin_page: Option<String>,
    /// Bounded per-range telemetry for the Connections tab (step 6, ADR-0017): an exact
    /// partition of the file with exact byte sums, capped at
    /// [`segments::TELEMETRY_CAP`] ranges. Empty until the job has a plan.
    pub segments: Vec<segments::SegmentTelemetry>,
    /// Per-connection-slot telemetry (`1..=N`) for the download dialog's connection table
    /// (`N.`, `Downloaded`, `Info`).
    pub connections: Vec<segments::ConnectionTelemetry>,
}

impl JobSnapshot {
    /// Which restart question the job waits for, or nothing when it is not in `NeedsRestart`:
    /// `"ranges"` when a resume was answered with the whole file, `"last_modified"`
    /// when the reply's date differs from the recorded one, `"corruption"` when the
    /// 64-byte resume-seam check failed three times (ADR-0078). The host forwards
    /// the reason so the box carries that wording; the detail itself is the question.
    pub fn restart_reason(&self) -> Option<&'static str> {
        if self.state != JobState::NeedsRestart {
            return None;
        }
        match self.detail.as_deref() {
            Some(RESTART_DETAIL_LAST_MODIFIED) => Some("last_modified"),
            Some(RESTART_DETAIL_CORRUPTION) => Some("corruption"),
            Some(RESTART_DETAIL_RESUME_UNSUPPORTED) => Some("ranges"),
            _ => None,
        }
    }
}

/// Handle to one job. The only way to mutate a running job; commands are sent to the
/// Job actor that owns the segment table (plan 3.3).
#[derive(Clone, Debug)]
pub struct JobHandle {
    inner: Arc<job::JobHandleInner>,
}

impl JobHandle {
    pub fn id(&self) -> &str {
        &self.inner.id
    }

    /// I7: lossless pause. The writer drains, the part file is fsynced, the segment table is
    /// committed, and only then does the job report `Paused`.
    pub async fn pause(&self) -> Result<(), DownloadError> {
        self.inner.pause().await
    }

    pub async fn resume(&self) -> Result<(), DownloadError> {
        self.inner.resume().await
    }

    /// Answers the "download from the beginning?" question: `true` resets the plan and starts
    /// from byte 0; `false` leaves the job paused with its bytes.
    pub async fn restart_from_zero(&self, restart: bool) -> Result<(), DownloadError> {
        self.inner.restart_from_zero(restart).await
    }

    /// Resets a completed job whose published file is gone to byte 0 in place, leaving it Paused
    /// for the queue (ADR-0102).
    pub async fn restart_completed(&self) -> Result<(), DownloadError> {
        self.inner.restart_completed().await
    }

    pub async fn queue(&self) -> Result<(), DownloadError> {
        self.inner.queue().await
    }

    /// Abandons the job and removes its part file. Already-published files stay.
    pub async fn cancel(&self) -> Result<(), DownloadError> {
        self.inner.cancel().await
    }

    /// Sets this job's speed limit in bytes per second at runtime; 0 clears it (plan 4.9,
    /// ADR-0015). Applies immediately to a running download and persists.
    pub async fn set_speed_limit(&self, bytes_per_sec: u64) -> Result<(), DownloadError> {
        self.inner.set_speed_limit(bytes_per_sec).await
    }

    pub async fn snapshot(&self) -> Result<JobSnapshot, DownloadError> {
        self.inner.snapshot().await
    }

    /// Resolves when the job reaches a terminal state: `Completed`, `Cancelled`, or `Failed`.
    pub async fn join(&self) -> Result<Completed, DownloadError> {
        self.inner.join().await
    }

    /// Re-points the job to a new source address and validates identity against durable bytes (plan 4.7).
    pub async fn refresh(&self, req: impl Into<RefreshRequest>) -> Result<(), DownloadError> {
        self.inner.refresh(req.into()).await
    }

    /// Applies the name, folder and checksum the user chose in the file-info dialog to a job that
    /// already exists and may already be downloading (P-37). The bytes move with the folder: a
    /// same-volume move is a rename, a cross-volume move copies what has arrived, and the stream
    /// stays open in both cases, so a single-use link is not asked again.
    pub async fn adopt(&self, req: AdoptRequest) -> Result<(), DownloadError> {
        self.inner.adopt(req).await
    }

    /// Returns the source history for this job (plan 4.7 & 5, invariant I9).
    pub async fn source_history(&self) -> Result<Vec<SourceHistoryEntry>, DownloadError> {
        self.inner.source_history().await
    }
}

/// The most connections one download may use: the target computation clamps at 32 (ADR-0069),
/// while the configured default stays 8.
pub const MAX_CONNECTIONS_PER_FILE: usize = 32;

#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Redirects followed before giving up (plan 4.3: 10).
    pub max_redirects: usize,
    /// Retries for retryable failures such as a body shorter than declared (plan 4.8; default 8).
    pub max_retries: u32,
    /// Base backoff between retries (plan 4.8: 1 s, doubling, capped, jittered). Tests use zero.
    pub retry_backoff: Duration,
    /// Sends `Referer` and `Cookie` when the extension hands them over (plan 5.2).
    pub headers: Vec<(String, String)>,
    /// Connections a single job may use at once (plan 4.4; capped at [`MAX_CONNECTIONS_PER_FILE`]).
    pub max_conns: usize,
    /// Bytes between checkpoints (plan 4.5: default 8 MiB). A checkpoint fsyncs the part file
    /// and then commits the segment table, so this bounds how much a crash re-downloads.
    pub checkpoint_bytes: u64,
    /// Wall-clock bound on the checkpoint interval, for slow connections (plan 4.5: 2 s).
    pub checkpoint_interval: Duration,
    /// Stall timeout before an inactive connection is replaced: 30 s in multi-connection mode
    /// and 300 s when the server has refused byte ranges (single-stream mode). Anchor keeps
    /// the bytes a stalled connection already wrote rather than rolling back (ADR-0081).
    pub stall_timeout: Duration,
    /// Smallest slice worth opening another connection for at broadband speed (116,800 bytes by
    /// default); below that measured rate it uses a tenth of this (11,680 by default), chosen at
    /// every split decision from the job's rate meter (ADR-0079). The first split of a fresh stream
    /// starts at ten times the source's progress plus one 11,680-byte block (116,800 when nothing
    /// has been read), and later splits at the source chunk's midpoint (ADR-0056).
    pub min_split_size: u64,
    /// Maximum concurrent active downloads (plan 4.9; default 3).
    pub max_concurrent_jobs: usize,
    /// Connection budget across all jobs (plan 4.9; default 32).
    pub global_max_conns: usize,
    /// Global speed limit in bytes per second (plan 4.9).
    pub global_speed_limit: Option<u64>,
    /// Allow untrusted/self-signed certificates (e.g. for local test servers like anchor-test.local or private CAs).
    pub accept_invalid_certs: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_redirects: 10,
            max_retries: 8,
            retry_backoff: Duration::from_secs(1),
            headers: Vec::new(),
            max_conns: 8,
            checkpoint_bytes: 8 * 1024 * 1024,
            checkpoint_interval: Duration::from_secs(2),
            stall_timeout: Duration::from_secs(30),
            min_split_size: 116_800,
            max_concurrent_jobs: 3,
            global_max_conns: 32,
            global_speed_limit: None,
            accept_invalid_certs: false,
        }
    }
}

/// Keys of the persisted settings rows (ADR-0013). Values are strings; the engine applies the
/// ones it owns and leaves every other row stored for the clients.
pub mod settings_keys {
    /// Connections a single download may use ("Connections per file" in the UI).
    pub const MAX_CONNS_PER_FILE: &str = "max_conns_per_file";
    /// Maximum concurrent active downloads (queue depth).
    pub const MAX_CONCURRENT_JOBS: &str = "max_concurrent_jobs";
    /// Connection budget shared by all jobs.
    pub const GLOBAL_MAX_CONNS: &str = "global_max_conns";
    /// Default destination folder for jobs that do not name one.
    pub const DEFAULT_DOWNLOAD_DIR: &str = "default_download_dir";
    /// Global speed limit in bytes per second; 0 or absent means unlimited (ADR-0015).
    pub const SPEED_LIMIT_GLOBAL: &str = "speed_limit_global";
    /// Show a log console on the next app launch (the Qt GUI reads this before its window).
    pub const DEBUG_MODE: &str = "debug_mode";
    /// Start downloading immediately while showing the Download File Info dialog (default on):
    /// the add dialog's request becomes the transfer, adopted when Start is pressed.
    pub const START_IMMEDIATELY: &str = "start_immediately";
}

/// Live settings a running engine may change without a restart (ADR-0013).
///
/// Plain atomics — deliberately not a new `Mutex` around engine or job state. `EngineConfig`
/// seeds these at `Engine::new`; `Engine::set_setting` updates them and persists the value;
/// the queue scheduler reads them on every tick.
#[derive(Debug)]
pub struct RuntimeKnobs {
    max_conns_per_file: AtomicUsize,
    max_concurrent_jobs: AtomicUsize,
    global_max_conns: AtomicUsize,
}

impl RuntimeKnobs {
    fn from_config(config: &EngineConfig) -> Self {
        Self {
            max_conns_per_file: AtomicUsize::new(config.max_conns.max(1)),
            max_concurrent_jobs: AtomicUsize::new(config.max_concurrent_jobs.max(1)),
            global_max_conns: AtomicUsize::new(config.global_max_conns.max(1)),
        }
    }

    /// Connections a single download may use.
    pub fn max_conns_per_file(&self) -> usize {
        self.max_conns_per_file.load(Ordering::Relaxed)
    }

    /// Maximum concurrent active downloads.
    pub fn max_concurrent_jobs(&self) -> usize {
        self.max_concurrent_jobs.load(Ordering::Relaxed)
    }

    /// Connection budget shared by all jobs.
    pub fn global_max_conns(&self) -> usize {
        self.global_max_conns.load(Ordering::Relaxed)
    }

    pub fn set_max_conns_per_file(&self, value: usize) {
        self.max_conns_per_file
            .store(value.max(1), Ordering::Relaxed);
    }

    pub fn set_max_concurrent_jobs(&self, value: usize) {
        self.max_concurrent_jobs
            .store(value.max(1), Ordering::Relaxed);
    }

    pub fn set_global_max_conns(&self, value: usize) {
        self.global_max_conns.store(value.max(1), Ordering::Relaxed);
    }
}
