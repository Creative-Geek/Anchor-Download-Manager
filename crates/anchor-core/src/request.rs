//! Request and result types for creating, adopting, refreshing, and probing downloads.

use std::path::PathBuf;
use std::sync::Arc;

use url::Url;

use crate::{Priority, Progress, ProgressFn};

/// What to do when the target file name already exists (ADR-0018, step 7).
///
/// The app asks the user; the policy is the answer, and the engine applies it while creating the
/// job — so the choice governs rather than advises.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ExistsPolicy {
    /// Historical behaviour: publish without clobbering, bumping to `name (N).ext` if the name is
    /// taken at publication time.
    #[default]
    Auto,
    /// Resolve the first free `name (N).ext` while creating the job, so the name the dialog showed
    /// is the published name. Publication still bumps again if the name is taken meanwhile (AF3c).
    Rename,
    /// Remove the existing target and the part file of the job that owned it before the first
    /// byte, then publish under the original name (AF3g).
    Overwrite,
    /// Resume the job that owns the target, or create a job already `Completed` when the target is
    /// complete at the probed size and no byte needs fetching (AF3d/AF3e). With neither, the add
    /// fails with `NothingToResume` (AF3f).
    Resume,
}

impl ExistsPolicy {
    /// The wire spelling, as `add_job`'s optional `exists_policy` field. Unknown values are
    /// treated as absent by [`ExistsPolicy::from_wire`], so an older host cannot be confused.
    pub fn as_str(self) -> &'static str {
        match self {
            ExistsPolicy::Auto => "auto",
            ExistsPolicy::Rename => "rename",
            ExistsPolicy::Overwrite => "overwrite",
            ExistsPolicy::Resume => "resume",
        }
    }

    /// Parses the wire value; `None`/unknown reads as `Auto` (absent field = historical
    /// behaviour), so a client built against another revision still interoperates.
    pub fn from_wire(value: Option<&str>) -> Self {
        match value.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("rename") => ExistsPolicy::Rename,
            Some(v) if v.eq_ignore_ascii_case("overwrite") => ExistsPolicy::Overwrite,
            Some(v) if v.eq_ignore_ascii_case("resume") => ExistsPolicy::Resume,
            _ => ExistsPolicy::Auto,
        }
    }
}

#[derive(Clone, Default)]
pub struct DownloadRequest {
    pub url: String,
    pub dest_dir: PathBuf,
    pub progress: Option<ProgressFn>,
    /// Extra request headers handed over by the browser extension (plan 5.2): `Referer`,
    /// `Cookie`, `Authorization`. `User-Agent` and `Range` are ignored here (plan 4.3 and
    /// the identity rule in 4.4): the engine owns those.
    pub headers: Vec<(String, String)>,
    /// Optional verification checksum: `(algorithm, hex_digest)`.
    pub checksum: Option<(String, String)>,
    /// Job priority for queue scheduling (plan 4.9: default Normal).
    pub priority: Priority,
    /// Optional speed limit in bytes per second (plan 4.9).
    pub speed_limit: Option<u64>,
    /// Optional custom file name specified by the user or browser.
    pub file_name: Option<String>,
    /// Whether the job should be initialized in the Paused state.
    pub paused: bool,
    /// What to do when the target name already exists (ADR-0018).
    pub exists_policy: ExistsPolicy,
    /// The page the download was started from, handed over by the browser extension. Shown and
    /// reopened by "Refresh download address"; never fetched.
    pub origin_page: Option<String>,
    /// What the add dialog's probe already learned. When present the job starts from these facts
    /// instead of probing again, so a single-use link is asked once.
    pub probe: Option<Probe>,
    /// The dialog that started this job is still open (P-37): write at full speed up to this
    /// many bytes, then trickle, so a dialog left open cannot fill the disk. "Start download"
    /// clears it. `None` for every ordinary add.
    pub dialog_cap: Option<u64>,
    /// Pre-resolved HLS media segment URLs supplied by the extension, when available.
    pub segment_urls: Vec<String>,
    /// Per-segment `#EXTINF` durations (seconds) parallel to `segment_urls`.
    pub segment_durations: Vec<f64>,
    /// Serialized form body for a POST-initiated download, if applicable.
    pub post_data: Option<String>,
    /// Content-Type of `post_data`.
    pub post_content_type: Option<String>,
    /// Original POST body preserved across a 301/302/303 downgrade to GET.
    pub prior_post_data: Option<String>,
    /// Content-Type of `prior_post_data`.
    pub prior_post_content_type: Option<String>,
}

impl DownloadRequest {
    pub fn new(url: impl Into<String>, dest_dir: impl Into<PathBuf>) -> Self {
        Self {
            url: url.into(),
            dest_dir: dest_dir.into(),
            progress: None,
            headers: Vec::new(),
            checksum: None,
            priority: Priority::Normal,
            speed_limit: None,
            file_name: None,
            paused: false,
            exists_policy: ExistsPolicy::Auto,
            origin_page: None,
            probe: None,
            dialog_cap: None,
            segment_urls: Vec::new(),
            segment_durations: Vec::new(),
            post_data: None,
            post_content_type: None,
            prior_post_data: None,
            prior_post_content_type: None,
        }
    }

    pub fn on_progress(mut self, f: impl Fn(Progress) + Send + Sync + 'static) -> Self {
        self.progress = Some(Arc::new(f));
        self
    }

    /// Same as [`DownloadRequest::on_progress`] but for an already-shared callback, so
    /// callers can hand the same closure to many jobs (the CLI's event printer).
    pub fn on_progress_shared(mut self, f: ProgressFn) -> Self {
        self.progress = Some(f);
        self
    }

    pub fn with_file_name(mut self, file_name: impl Into<String>) -> Self {
        self.file_name = Some(file_name.into());
        self
    }

    pub fn paused(mut self, paused: bool) -> Self {
        self.paused = paused;
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn with_checksum(mut self, algo: impl Into<String>, hex: impl Into<String>) -> Self {
        self.checksum = Some((algo.into(), hex.into()));
        self
    }

    pub fn with_priority(mut self, priority: Priority) -> Self {
        self.priority = priority;
        self
    }

    pub fn with_speed_limit(mut self, speed_limit: u64) -> Self {
        self.speed_limit = Some(speed_limit);
        self
    }

    /// Sets the file-exists policy applied while the job is created (ADR-0018).
    pub fn with_exists_policy(mut self, policy: ExistsPolicy) -> Self {
        self.exists_policy = policy;
        self
    }

    /// Records the page the download was started from, so "Refresh download address" can reopen it
    /// later.
    pub fn with_origin_page(mut self, page: impl Into<String>) -> Self {
        let page = page.into();
        let trimmed = page.trim();
        self.origin_page = (!trimmed.is_empty()).then(|| trimmed.to_string());
        self
    }

    /// Starts the job from the add dialog's probe instead of probing again.
    pub fn with_probe(mut self, probe: Probe) -> Self {
        self.probe = Some(probe);
        self
    }

    /// Marks the job as owned by an open file-info dialog: full speed to `cap` bytes, then a
    /// trickle, until Start adopts it (P-37).
    pub fn with_dialog_cap(mut self, cap: u64) -> Self {
        self.dialog_cap = Some(cap);
        self
    }

    /// Attaches pre-resolved HLS segment URLs parsed by the browser extension.
    pub fn with_segment_urls(mut self, urls: Vec<String>) -> Self {
        self.segment_urls = urls;
        self
    }

    /// Attaches per-segment `#EXTINF` durations (in seconds) parallel to `segment_urls`.
    pub fn with_segment_durations(mut self, durations: Vec<f64>) -> Self {
        self.segment_durations = durations;
        self
    }

    /// Attaches a POST request body and optional Content-Type for the download.
    pub fn with_post_data(
        mut self,
        post_data: impl Into<String>,
        content_type: Option<String>,
    ) -> Self {
        self.post_data = Some(post_data.into());
        self.post_content_type = content_type;
        self
    }

    /// Attaches the original POST request body preserved across a 301/302/303 downgrade.
    pub fn with_prior_post_data(
        mut self,
        post_data: impl Into<String>,
        content_type: Option<String>,
    ) -> Self {
        self.prior_post_data = Some(post_data.into());
        self.prior_post_content_type = content_type;
        self
    }
}

/// What "Start download" changes about a job that already exists (P-37).
///
/// The dialog creates the job as soon as it opens, so by the time Start is pressed the transfer
/// may already be running. Everything that identifies the source — URL, headers, the bytes on
/// disk — stays; only the destination the user chose moves.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdoptRequest {
    /// The folder the finished file will live in.
    pub dest_dir: PathBuf,
    /// The name the finished file will take.
    pub file_name: String,
    /// Verification checksum chosen in the dialog; `None` leaves the file unchecked.
    pub checksum: Option<(String, String)>,
}

impl AdoptRequest {
    pub fn new(dest_dir: impl Into<PathBuf>, file_name: impl Into<String>) -> Self {
        Self {
            dest_dir: dest_dir.into(),
            file_name: file_name.into(),
            checksum: None,
        }
    }

    pub fn with_checksum(mut self, algo: impl Into<String>, hex: impl Into<String>) -> Self {
        self.checksum = Some((algo.into(), hex.into()));
        self
    }
}

/// Request to re-point a job to a new source address (plan 4.7).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefreshRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub force: bool,
}

impl RefreshRequest {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
            force: false,
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }
}

impl From<&str> for RefreshRequest {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}

impl From<String> for RefreshRequest {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

impl From<&String> for RefreshRequest {
    fn from(s: &String) -> Self {
        Self::new(s.as_str())
    }
}

/// An entry in the job's source history (plan 4.7 & 5, invariant I9).
/// Only the host is recorded; secrets and query parameters are never stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceHistoryEntry {
    pub job_id: String,
    pub at: i64,
    pub host: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completed {
    /// Final path of the downloaded file (inside `dest_dir`).
    pub path: PathBuf,
    /// Final file name (after resolution, sanitizing, and collision handling).
    pub file_name: String,
    pub size: u64,
}

/// What the probe learned about a resource.
#[derive(Debug, Clone)]
pub struct Probe {
    pub url: Url,
    /// Total size when the server declared one.
    pub total: Option<u64>,
    /// The server advertised `Accept-Ranges: bytes` on the plain probe, or answered the
    /// transfer's open-ended range with `206 Partial Content`.
    pub ranges_honoured: bool,
    pub content_disposition: Option<String>,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}
