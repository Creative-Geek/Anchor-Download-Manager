//! IPC & Native Messaging Protocol Definitions for Anchor Downloader.
//!
//! Defined in `docs/protocol.md` and ADR-0011.

use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("json serialization/deserialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
}

/// A request sent to `anchor-host`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub v: u32,
    pub id: String,
    pub action: Action,
}

impl Request {
    pub fn new(id: impl Into<String>, action: Action) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            action,
        }
    }
}

/// Action to perform on the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    Hello {
        token: String,
        #[serde(default)]
        client_version: String,
    },
    AddJob {
        url: String,
        #[serde(default)]
        dest_dir: Option<String>,
        #[serde(default)]
        file_name: Option<String>,
        #[serde(default)]
        priority: Option<u8>,
        #[serde(default)]
        headers: Option<HashMap<String, String>>,
        #[serde(default)]
        cookies: Option<String>,
        /// The page the download was started from. Reopened by "Refresh download address"
        /// ahead of the Referer. Absent for a typed URL.
        #[serde(default)]
        origin_page: Option<String>,
        #[serde(default)]
        checksum: Option<(String, String)>,
        #[serde(default)]
        paused: Option<bool>,
        /// File-exists policy for this add (ADR-0018): `"resume"`, `"rename"` or `"overwrite"`.
        /// Absent means the historical behaviour — publish without clobbering, bumping to
        /// `name (N).ext` when the name is taken.
        #[serde(default)]
        exists_policy: Option<String>,
        /// The add dialog's probe answer, when it has one. The job starts from these facts
        /// instead of probing again, so a link whose server allows one stream is asked once.
        #[serde(default)]
        facts: Option<Box<ProbeResultDto>>,
        /// The add dialog is still open (P-37): write at full speed up to this many bytes, then
        /// trickle, until Start adopts the job. Absent for every ordinary add.
        #[serde(default)]
        dialog_cap: Option<u64>,
        /// Pre-resolved HLS media segment URLs supplied by the extension.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        segment_urls: Option<Vec<String>>,
        /// Per-segment `#EXTINF` durations (seconds) parallel to `segment_urls`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        segment_durations: Option<Vec<f64>>,
        /// Serialized form body for a POST-initiated download, if applicable.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_data: Option<String>,
        /// Content-Type of `post_data`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_content_type: Option<String>,
        /// Original POST body preserved across a 301/302/303 downgrade to GET.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prior_post_data: Option<String>,
        /// Content-Type of `prior_post_data`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prior_post_content_type: Option<String>,
    },
    PauseJob {
        job_id: String,
    },
    /// Start applies the file-info dialog's name, folder and checksum to the job it created when
    /// it opened (P-37). The transfer is not restarted: a folder change moves the part file under
    /// the live connection, so a single-use link is never asked twice.
    AdoptJob {
        job_id: String,
        dest_dir: String,
        file_name: String,
        #[serde(default)]
        checksum: Option<(String, String)>,
        /// `true` for Download Later (adopt, then pause), `false` for Start (adopt, then run).
        #[serde(default)]
        paused: bool,
    },
    ResumeJob {
        job_id: String,
    },
    /// Answer to the "download this file from the beginning?" prompt.
    /// `restart: true` resets the segment plan and starts from byte 0; `false` leaves the job
    /// paused with its bytes (ADR-0059).
    RestartJob {
        job_id: String,
        #[serde(default)]
        restart: bool,
    },
    CancelJob {
        job_id: String,
    },
    /// Sets one download's runtime speed limit in bytes per second; 0 clears it (ADR-0015).
    /// Never part of the Add dialog: the limit is applied to a job that already exists.
    SetJobSpeedLimit {
        job_id: String,
        #[serde(default)]
        bytes_per_sec: u64,
    },
    RemoveJob {
        job_id: String,
        #[serde(default)]
        delete_file: bool,
    },
    RefreshJob {
        job_id: String,
        new_url: String,
        #[serde(default)]
        headers: Option<HashMap<String, String>>,
        #[serde(default)]
        cookies: Option<String>,
    },
    PauseAll,
    ResumeAll,
    ListJobs,
    GetJob {
        job_id: String,
    },
    EnqueuePrompt {
        prompt: DownloadPrompt,
    },
    PopPrompt,
    ListPrompts,
    /// Drops a queued prompt that no window took (for example, the native-messaging bridge's
    /// five-second handoff wait expired). It never dispatches the prompt and never creates a job.
    RemovePrompt {
        prompt_id: String,
    },
    /// Asks this connection to receive `Event` frames (docs/protocol.md 2.15). A connection
    /// choice, not a host setting: clients that do not subscribe see exactly the request/reply
    /// stream they saw before.
    Subscribe,
    GetSettings,
    SetSettings {
        settings: SettingsDto,
    },
    Probe {
        url: String,
        #[serde(default)]
        headers: Option<HashMap<String, String>>,
        #[serde(default)]
        cookies: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_data: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_content_type: Option<String>,
    },
    /// Read-only target check for the file-exists prompt and the disk preflight (ADR-0018).
    /// `dest_dir` falls back to the persisted default exactly as `AddJob` does. `job_id` names
    /// the dialog's own job (the one created when the window opened), so the answer can say how
    /// much of the declared length it has not yet taken from the volume (ADR-0097).
    CheckTarget {
        #[serde(default)]
        dest_dir: Option<String>,
        file_name: String,
        #[serde(default)]
        job_id: Option<String>,
    },
    /// Asks the daemon to stop (ADR-0023).
    ///
    /// The window's Exit is the whole application leaving, so it takes the daemon with it: no
    /// download keeps running with no window on screen to stop or watch it. The reply is written
    /// before the daemon begins to stop, so the client sees its answer even when it is already
    /// tearing its side down.
    Shutdown,
}

/// Response returned from `anchor-host`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub v: u32,
    pub id: String,
    #[serde(flatten)]
    pub result: ResponseResult,
}

impl Response {
    pub fn ok(id: impl Into<String>, data: ResponseData) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            result: ResponseResult::Ok { data },
        }
    }

    pub fn error(id: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            id: id.into(),
            result: ResponseResult::Error {
                error: message.into(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ResponseResult {
    Ok {
        #[serde(flatten)]
        data: ResponseData,
    },
    Error {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseData {
    Hello {
        host_version: String,
        uptime_secs: u64,
    },
    JobAdded {
        job_id: String,
        /// The row as the engine sees it just after the add. The file-info dialog creates the
        /// job when it opens (P-37), so this is where its name and size come from without a
        /// second round trip. Absent from hosts that predate the field.
        #[serde(default)]
        job: Option<Box<JobSummaryDto>>,
    },
    JobList {
        jobs: Vec<JobSummaryDto>,
    },
    JobDetail {
        /// Boxed so one job summary does not inflate every `ResponseResult` in flight.
        job: Option<Box<JobSummaryDto>>,
    },
    Prompt {
        /// Boxed so one prompt does not inflate every `ResponseResult` in flight.
        prompt: Option<Box<DownloadPrompt>>,
    },
    PromptList {
        prompts: Vec<DownloadPrompt>,
    },
    ProbeResult {
        result: ProbeResultDto,
    },
    TargetCheck {
        result: TargetCheckDto,
    },
    Settings {
        settings: SettingsDto,
    },
    Empty,
}

/// A server-pushed change frame, sent only to connections that asked with `subscribe`
/// (docs/protocol.md 2.15). It carries no request id: it is not an answer to anything.
///
/// `jobs_changed` is a *full* snapshot, not a delta, so a client replaces whatever it held and a
/// frame that never arrives (or is coalesced away) cannot desync it — the next frame restates
/// the world. That property is what lets a slow connection drop frames instead of queueing them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub v: u32,
    #[serde(flatten)]
    pub kind: EventKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum EventKind {
    /// The whole job list, exactly the shape `list_jobs` answers with.
    JobsChanged { jobs: Vec<JobSummaryDto> },
    /// A browser prompt is waiting in the queue. A nudge, not a delivery: the client still calls
    /// `pop_prompt` to take it, so cookies never travel in an event.
    PromptAvailable,
}

impl Event {
    pub fn jobs_changed(jobs: Vec<JobSummaryDto>) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: EventKind::JobsChanged { jobs },
        }
    }

    pub fn prompt_available() -> Self {
        Self {
            v: PROTOCOL_VERSION,
            kind: EventKind::PromptAvailable,
        }
    }
}

/// Pre-download probe result providing server filename, content length, and range support.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResultDto {
    pub url: String,
    pub final_url: String,
    pub file_name: String,
    pub total_len: Option<u64>,
    pub ranges_honoured: bool,
    #[serde(default)]
    pub content_type: Option<String>,
    /// The raw `Content-Disposition`, so an add can reuse the probe's evidence instead of asking
    /// the server a second time (`add_job`'s `facts`).
    #[serde(default)]
    pub content_disposition: Option<String>,
    #[serde(default)]
    pub etag: Option<String>,
    #[serde(default)]
    pub last_modified: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// What the read-only target check found (ADR-0018, `Action::CheckTarget`).
///
/// Every field is advice for the add flow: the check creates, deletes and touches nothing, and a
/// client that ignores it still gets the engine's own no-clobber publication.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TargetCheckDto {
    /// Destination folder the check resolved (the persisted default when the request omitted it).
    pub dest_dir: String,
    /// The name that was checked.
    pub file_name: String,
    pub exists: bool,
    /// Size of the existing target, when it exists and is readable.
    #[serde(default)]
    pub existing_size: Option<u64>,
    /// First free `name (N).ext` the publish step would pick; `file_name` itself when it is free.
    pub suggested_name: String,
    /// The persisted job that owns `dest_dir/file_name`, if there is one. The dialog offers to
    /// resume it instead of starting a duplicate.
    #[serde(default)]
    pub resumable_job_id: Option<String>,
    /// Bytes available to this user on the volume holding `dest_dir`, or `None` when it cannot be
    /// read (then the preflight is skipped silently and a full volume still fails as `Disk`).
    #[serde(default)]
    pub free_space: Option<u64>,
    /// Bytes of the job named by the request's `job_id` not yet on the destination volume:
    /// `total - allocated`, where allocated is what the part file really holds (ADR-0097). A
    /// sparse part file reports only what was written, a filesystem without sparse support
    /// reports the reserved length, and a folder the job has not moved to yet reports the whole
    /// total. `None` when the request named no job or its size is unknown.
    #[serde(default)]
    pub part_remaining: Option<u64>,
    /// The same figure for `resumable_job_id`, so a resume warns on what that job still needs,
    /// not on its whole declared length. `None` when no resumable job was found or its size is
    /// unknown.
    #[serde(default)]
    pub resumable_remaining: Option<u64>,
}

/// Download prompt received from browser extension awaiting user confirmation / destination selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadPrompt {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub file_name: Option<String>,
    #[serde(default)]
    pub dest_dir: Option<String>,
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default)]
    pub cookies: Option<String>,
    /// The page the capture came from (`origin_page` in the browser handoff); empty when the
    /// download started from a typed URL or a direct link.
    #[serde(default)]
    pub origin_page: Option<String>,
    /// Where the browser's chain ended, when the extension saw it. The dialog starts its job
    /// from this address, so the transfer does not walk the hop again (P-37).
    #[serde(default)]
    pub final_url: Option<String>,
    /// The browser's decoded download total (`DownloadItem.totalBytes`). It lets the file-info
    /// dialog show a size before sending a request, using the captured browser metadata.
    /// `0` means unknown; the transfer's first response supplies it.
    #[serde(default)]
    pub size: Option<u64>,
    /// The MIME type the browser observed, when it had one.
    #[serde(default)]
    pub mime: Option<String>,
    /// Pre-resolved HLS media segment URLs supplied by the extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_urls: Option<Vec<String>>,
    /// Per-segment `#EXTINF` durations (seconds) parallel to `segment_urls`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment_durations: Option<Vec<f64>>,
    /// Serialized POST request body captured by the extension, if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_data: Option<String>,
    /// Content-Type of `post_data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_content_type: Option<String>,
    /// Original POST body preserved across a 301/302/303 downgrade to GET.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_post_data: Option<String>,
    /// Content-Type of `prior_post_data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_post_content_type: Option<String>,
    /// Version the browser extension reported with the handoff. `None` for an extension old
    /// enough not to send one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension_version: Option<String>,
    /// False when the host judged the extension older than itself. Default true so an older
    /// host's prompt (which has no such field) does not warn.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub extension_ok: bool,
}

fn default_true() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

/// One byte range of a job as the Connections tab draws it (step 6, ADR-0017).
///
/// `start` and `end` are inclusive, mirroring the engine's segment table: the ranges tile the
/// file exactly, so a client draws every byte once.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SegmentDto {
    pub start: u64,
    /// Inclusive end offset.
    pub end: u64,
    pub done: u64,
    /// `idle` | `partial` | `active` | `complete` | `failed` (engine
    /// `segments::SegmentState::as_str`). Unknown values read as idle on a client.
    pub state: String,
}

/// Per-connection slot status for the download dialog's connection list (`N.`, `Downloaded`,
/// `Info`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionDto {
    /// 1-based connection slot index (`1..=N`).
    pub id: usize,
    /// Cumulative bytes downloaded by this connection slot across all segments it has worked on.
    pub downloaded: u64,
    /// Slot status text (`"Connecting..."`, `"Receiving data..."`, `"Completed."`, `"Disconnect."`).
    pub status: String,
}

/// Snapshot summary of a job transferred across the IPC boundary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JobSummaryDto {
    pub id: String,
    /// The address the transfer is currently using (the redirect target once it is known).
    pub url: String,
    /// The address the user added, before any redirect. Duplicate lookup keys on the address the
    /// handoff resolved to (ADR-0145), or on this one when no redirect was reported; an older host
    /// sends nothing and the client falls back to `url`.
    #[serde(default)]
    pub original_url: String,
    pub file_name: String,
    /// A `Content-Disposition` name the server sent after the job started under another name.
    /// The GUI asks the late-name confirmation prompt in the download dialog and adopts it through `adopt_job`.
    #[serde(default)]
    pub server_file_name: Option<String>,
    pub dest_dir: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub estimated_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloaded_duration_secs: Option<f64>,
    pub state: String,
    pub state_detail: Option<String>,
    /// The failure kind when `state` is `Failed`: `network`, `disk`, `http`, `source_changed`,
    /// `io` or `checksum`. Absent for any other state, and an older host sends nothing.
    ///
    /// `source_changed` is a source result: the attempt ended because the reply was not the file
    /// (expired address, sign-in page). A client renders it as "Link expired" and offers the
    /// renewal box; it is a result, not a state (ADR-0071).
    #[serde(default)]
    pub fail_kind: Option<String>,
    /// Which `NeedsRestart` question the job waits for: `ranges` when a resume was answered with
    /// the whole file, `last_modified` when the reply's date differs from the recorded one. Absent
    /// for every other state. The two questions have different wording but the same Yes (restart
    /// from zero) and No (keep the bytes).
    #[serde(default)]
    pub restart_reason: Option<String>,
    /// A one-shot informational notice to show the user, e.g. `"single_stream"` after a corruption
    /// mismatch collapsed the download to one connection (ADR-0077). Absent for every
    /// ordinary job. A host built before the field existed sends nothing.
    #[serde(default)]
    pub notice: Option<String>,
    pub speed: u64,
    pub priority: u8,
    pub created_at: i64,
    /// Unix timestamp (seconds) of the last start or resume ("last try date").
    #[serde(default)]
    pub last_activated: i64,
    /// Unix timestamp (seconds) when the job first started transferring, if it did.
    #[serde(default)]
    pub started_at: Option<i64>,
    /// Unix timestamp (seconds) when the job completed, if it did.
    #[serde(default)]
    pub completed_at: Option<i64>,
    /// Per-download speed limit in bytes per second (`None` = no limit, ADR-0015).
    #[serde(default)]
    pub speed_limit: Option<u64>,
    /// Origin / Referer URL captured when the download was added.
    #[serde(default)]
    pub referer: Option<String>,
    /// The page the download was started from (parent web page): the first choice for
    /// "Refresh download address".
    #[serde(default)]
    pub origin_page: Option<String>,
    /// Bounded per-range telemetry, an exact partition of the file (step 6, ADR-0017). A host
    /// built before the field existed sends nothing; the tab then draws no rows.
    ///
    /// A boxed slice rather than a `Vec`: the list is built once per response and never grown,
    /// and the field is a quarter of a job summary that travels in an enum of response bodies.
    #[serde(default)]
    pub segments: Box<[SegmentDto]>,
    /// Per-connection slot telemetry (`1..=N`) with cumulative bytes and status text.
    #[serde(default)]
    pub connections: Box<[ConnectionDto]>,
}

/// Persisted, user-visible settings exchanged with the host (ADR-0013).
///
/// Every field carries a serde default so a client built against another revision still
/// deserializes; the defaults equal `EngineConfig`'s, so a missing stored row means "engine
/// default".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsDto {
    /// Connections a single download may use (the sidebar "Connections per file").
    #[serde(default = "default_max_conns_per_file")]
    pub max_conns_per_file: usize,
    /// Maximum concurrent active downloads (queue depth).
    #[serde(default = "default_max_concurrent_jobs")]
    pub max_concurrent_jobs: usize,
    /// Default download folder for new jobs without an explicit destination.
    #[serde(default)]
    pub default_download_dir: Option<String>,
    /// Global speed limit in bytes per second; 0 = no limit (ADR-0015). The sidebar control and
    /// the status-bar chip both mirror this one value.
    #[serde(default)]
    pub speed_limit_global: u64,
    /// Show a log console on the next app launch.
    #[serde(default)]
    pub debug_mode: bool,
    /// "Start downloading immediately while displaying Download File Info dialog" (`start_immediately`,
    /// default on): the add dialog's probe becomes the transfer, so Start adopts a download already
    /// in flight instead of asking the server twice. Off means the dialog makes no request for a
    /// browser capture and Start's request is the first.
    #[serde(default = "default_start_immediately")]
    pub start_immediately: bool,
}

fn default_max_conns_per_file() -> usize {
    8
}

fn default_start_immediately() -> bool {
    true
}

fn default_max_concurrent_jobs() -> usize {
    3
}

impl Default for SettingsDto {
    fn default() -> Self {
        Self {
            max_conns_per_file: default_max_conns_per_file(),
            max_concurrent_jobs: default_max_concurrent_jobs(),
            default_download_dir: None,
            speed_limit_global: 0,
            debug_mode: false,
            start_immediately: true,
        }
    }
}

/// Encodes a message as a newline-delimited JSON string.
pub fn encode_message<T: Serialize>(val: &T) -> Result<String, ProtoError> {
    let mut json = serde_json::to_string(val)?;
    json.push('\n');
    Ok(json)
}

/// Decodes a message from a JSON string line.
pub fn decode_message<'a, T: Deserialize<'a>>(s: &'a str) -> Result<T, ProtoError> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(ProtoError::Protocol("empty message line".into()));
    }
    serde_json::from_str(trimmed).map_err(ProtoError::from)
}

/// Standard named pipe path for Windows.
pub fn default_pipe_name(user: &str) -> String {
    format!(r"\\.\pipe\anchor-{user}")
}

/// Standard Unix domain socket path for Unix/macOS.
pub fn default_socket_path() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        PathBuf::from(home).join(".anchor").join("anchor.sock")
    } else {
        PathBuf::from("/tmp/anchor.sock")
    }
}

/// Maximum payload size allowed for Chromium Native Messaging (1 MB).
pub const MAX_NM_PAYLOAD_SIZE: u32 = 1024 * 1024;

/// Encodes a message for Chromium Native Messaging with a 4-byte little-endian length prefix.
pub fn encode_nm_message<T: Serialize>(val: &T) -> Result<Vec<u8>, ProtoError> {
    let json_bytes = serde_json::to_vec(val)?;
    let len = json_bytes.len();
    if len > MAX_NM_PAYLOAD_SIZE as usize {
        return Err(ProtoError::Protocol("message exceeds 1MB limit".into()));
    }
    let mut buf = Vec::with_capacity(4 + len);
    buf.extend_from_slice(&(len as u32).to_le_bytes());
    buf.extend_from_slice(&json_bytes);
    Ok(buf)
}

/// Decodes a message from Native Messaging bytes (supports both framed with 4-byte prefix or raw JSON slice).
pub fn decode_nm_message<'a, T: Deserialize<'a>>(bytes: &'a [u8]) -> Result<T, ProtoError> {
    if bytes.len() > (MAX_NM_PAYLOAD_SIZE as usize + 4) {
        return Err(ProtoError::Protocol("message exceeds 1MB limit".into()));
    }
    if bytes.len() >= 4 {
        let len = u32::from_le_bytes(bytes[0..4].try_into().unwrap()) as usize;
        if bytes.len() == 4 + len {
            return serde_json::from_slice(&bytes[4..]).map_err(ProtoError::from);
        }
    }
    serde_json::from_slice(bytes).map_err(ProtoError::from)
}

/// Asynchronously writes a length-prefixed Native Messaging message to a stream.
pub async fn write_nm_message<W: tokio::io::AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    val: &T,
) -> Result<(), ProtoError> {
    use tokio::io::AsyncWriteExt;
    let bytes = encode_nm_message(val)?;
    writer.write_all(&bytes).await.map_err(ProtoError::Io)?;
    writer.flush().await.map_err(ProtoError::Io)?;
    Ok(())
}

/// Asynchronously reads a length-prefixed Native Messaging message from a stream.
pub async fn read_nm_message<R: tokio::io::AsyncRead + Unpin, T: serde::de::DeserializeOwned>(
    reader: &mut R,
) -> Result<T, ProtoError> {
    use tokio::io::AsyncReadExt;
    let mut len_buf = [0u8; 4];
    reader
        .read_exact(&mut len_buf)
        .await
        .map_err(ProtoError::Io)?;
    let len = u32::from_le_bytes(len_buf);
    if len > MAX_NM_PAYLOAD_SIZE {
        return Err(ProtoError::Protocol(format!(
            "native messaging payload length {} exceeds 1MB limit",
            len
        )));
    }
    let mut payload = vec![0u8; len as usize];
    reader
        .read_exact(&mut payload)
        .await
        .map_err(ProtoError::Io)?;
    serde_json::from_slice(&payload).map_err(ProtoError::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_hello_request() {
        let req = Request::new(
            "1",
            Action::Hello {
                token: "secret-token".into(),
                client_version: "0.1.0".into(),
            },
        );
        let encoded = encode_message(&req).unwrap();
        assert!(encoded.ends_with('\n'));
        let decoded: Request = decode_message(&encoded).unwrap();
        assert_eq!(req, decoded);
    }

    #[test]
    fn roundtrip_add_job_response() {
        let resp = Response::ok(
            "2",
            ResponseData::JobAdded {
                job_id: "job-42".into(),
                job: None,
            },
        );
        let encoded = encode_message(&resp).unwrap();
        let decoded: Response = decode_message(&encoded).unwrap();
        assert_eq!(resp, decoded);
    }

    /// The wire shape of the one action that ends a process (ADR-0023), pinned: a rename or a
    /// stray field would leave the daemon unreachable-but-running while the window thinks it left.
    #[test]
    fn shutdown_action_is_a_bare_type_and_replies_ok() {
        let req = Request::new("7", Action::Shutdown);
        let encoded = encode_message(&req).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(encoded.trim()).unwrap(),
            serde_json::json!({"v": 1, "id": "7", "action": {"type": "shutdown"}})
        );
        let decoded: Request = decode_message(&encoded).unwrap();
        assert_eq!(decoded.action, Action::Shutdown);

        let resp = Response::ok("7", ResponseData::Empty);
        let decoded: Response = decode_message(&encode_message(&resp).unwrap()).unwrap();
        assert_eq!(decoded.result, resp.result);
    }

    /// `subscribe` is a bare action like `shutdown`: the connection asking for events sends no
    /// arguments, and a stray field would be a different request.
    #[test]
    fn subscribe_action_is_a_bare_type() {
        let req = Request::new("9", Action::Subscribe);
        let encoded = encode_message(&req).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(encoded.trim()).unwrap(),
            serde_json::json!({"v": 1, "id": "9", "action": {"type": "subscribe"}})
        );
        let decoded: Request = decode_message(&encoded).unwrap();
        assert_eq!(decoded.action, Action::Subscribe);
    }

    /// The change-feed wire shapes, pinned: an event is an id-less frame that says `event`, so a
    /// client can tell it apart from a reply before it decides what to do with it.
    #[test]
    fn events_are_id_less_frames_with_an_event_tag() {
        let ev = Event::jobs_changed(vec![]);
        let encoded = encode_message(&ev).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(encoded.trim()).unwrap(),
            serde_json::json!({"v": 1, "event": "jobs_changed", "jobs": []})
        );
        let decoded: Event = decode_message(&encoded).unwrap();
        assert_eq!(ev, decoded);

        let ev = Event::prompt_available();
        let encoded = encode_message(&ev).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(encoded.trim()).unwrap(),
            serde_json::json!({"v": 1, "event": "prompt_available"})
        );
        let decoded: Event = decode_message(&encoded).unwrap();
        assert_eq!(ev, decoded);
    }

    #[test]
    fn roundtrip_nm_codec() {
        let data = serde_json::json!({
            "v": 1,
            "type": "hello",
            "ext_version": "0.1.0"
        });
        let encoded = encode_nm_message(&data).unwrap();
        assert!(encoded.len() > 4);
        let len = u32::from_le_bytes(encoded[0..4].try_into().unwrap()) as usize;
        assert_eq!(len, encoded.len() - 4);

        let decoded: serde_json::Value = decode_nm_message(&encoded).unwrap();
        assert_eq!(decoded, data);
    }

    #[tokio::test]
    async fn roundtrip_nm_async_stream() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let data = serde_json::json!({"action": "test", "num": 123});

        write_nm_message(&mut client, &data).await.unwrap();
        let received: serde_json::Value = read_nm_message(&mut server).await.unwrap();
        assert_eq!(received, data);
    }
}
