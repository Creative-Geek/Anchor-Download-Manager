//! SQLite persistence for the engine. A single dedicated thread owns the connection;
//! the async engine and job actors only send commands to it. This prevents blocking SQLite
//! work from running on a Tokio worker thread (plan 3.3/5).

mod queries;
mod schema;

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use rusqlite::{Connection, OptionalExtension, params};

use crate::segments::{self, SegState};
use crate::{DownloadError, JobSnapshot, JobState, Priority, SourceHistoryEntry};

use self::queries::{
    checkpoint, delete_job, insert_job, insert_source_history, io_error, load_all,
    load_source_history, save_request_context, set_activity, set_state, sql_error, u64_to_i64,
    update_url,
};
use self::schema::migrate;

pub(super) const SCHEMA_VERSION: i64 = 2;

#[derive(Debug, Clone)]
pub(crate) struct StoredJob {
    pub id: String,
    pub url: String,
    pub original_url: String,
    pub dest_dir: PathBuf,
    pub file_name: String,
    pub part_path: PathBuf,
    pub total_len: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub accepts_ranges: Option<bool>,
    pub checksum: Option<(String, String)>,
    pub speed_limit: Option<u64>,
    pub priority: Priority,
    pub state: JobState,
    pub state_detail: Option<String>,
    pub created_at: i64,
    /// Last attempt to start or resume the job (last try date; default sort).
    pub last_activated: i64,
    /// First time the job actually started transferring, if it ever did.
    pub started_at: Option<i64>,
    pub completed_at: Option<i64>,
    pub segments: Vec<StoredSegment>,
    pub connections: Vec<segments::ConnectionTelemetry>,
    pub headers: Vec<(String, String)>,
    /// Pre-redirect headers kept for `original_url` fallback when `url` expires.
    pub prior_headers: Vec<(String, String)>,
    /// Active POST body for POST-initiated downloads (cleared after 301/302/303 downgrade).
    pub post_data: Option<String>,
    /// Content-Type for `post_data`.
    pub post_content_type: Option<String>,
    /// Original POST body preserved across a 301/302/303 downgrade for `original_url` fallback.
    pub prior_post_data: Option<String>,
    /// Content-Type for `prior_post_data`.
    pub prior_post_content_type: Option<String>,
    /// The page the download was started from, if the browser knew it.
    pub origin_page: Option<String>,
}

/// Request context persisted in `request_context` for pause/resume and `original_url` fallback.
#[derive(Clone, Debug, Default)]
pub(crate) struct StoredRequestContext {
    pub headers: Vec<(String, String)>,
    pub prior_headers: Vec<(String, String)>,
    pub post_data: Option<String>,
    pub post_content_type: Option<String>,
    pub prior_post_data: Option<String>,
    pub prior_post_content_type: Option<String>,
}

impl StoredJob {
    pub(crate) fn request_context(&self) -> StoredRequestContext {
        StoredRequestContext {
            headers: self.headers.clone(),
            prior_headers: self.prior_headers.clone(),
            post_data: self.post_data.clone(),
            post_content_type: self.post_content_type.clone(),
            prior_post_data: self.prior_post_data.clone(),
            prior_post_content_type: self.prior_post_content_type.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StoredSegment {
    pub start: u64,
    pub end: u64,
    pub done: u64,
    /// Live worker state for the snapshot path (step 6, ADR-0017).
    ///
    /// Transient: the store's `segments` table keeps `(start, end, done)` only, and a row read
    /// back is `Idle` (or `Complete` once the bytes are all there) — a fresh pass starts from
    /// bytes, not from a previous pass's worker assignments. [`crate::segments::SegmentTable`]
    /// fills this field whenever it mirrors itself back, which is what the Connections tab reads.
    pub state: SegState,
}

impl StoredSegment {
    /// A range known only by its bytes, as the store and the initial plan carry it.
    pub(crate) fn from_row(start: u64, end: u64, done: u64) -> Self {
        let len = if end >= start { end - start + 1 } else { 0 };
        let state = if done >= len {
            SegState::Complete
        } else {
            SegState::Idle
        };
        Self {
            start,
            end,
            done,
            state,
        }
    }

    /// The same range with a live worker state attached (snapshot path, ADR-0017).
    #[cfg(test)]
    pub(crate) fn with_state(self, state: SegState) -> Self {
        Self { state, ..self }
    }
}

impl StoredJob {
    pub fn snapshot(&self) -> JobSnapshot {
        // Workers can only be live while the job runs; a stopped job's stale worker states are
        // reported as bytes without an owner, so the tab's connection count never overstates
        // (ADR-0017 decision 6).
        let running = matches!(self.state, JobState::Downloading | JobState::Pausing);
        let referer = self
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("referer"))
            .map(|(_, v)| v.trim().to_string())
            .filter(|v| !v.is_empty());
        let connections = if running {
            self.connections.clone()
        } else if self.state == JobState::Completed {
            self.connections
                .iter()
                .map(|c| segments::ConnectionTelemetry {
                    state: segments::ConnectionState::Completed,
                    ..*c
                })
                .collect()
        } else {
            self.connections
                .iter()
                .map(|c| segments::ConnectionTelemetry {
                    state: segments::ConnectionState::Disconnected,
                    ..*c
                })
                .collect()
        };
        JobSnapshot {
            id: self.id.clone(),
            state: self.state,
            url: self.url.clone(),
            original_url: self.original_url.clone(),
            dest_dir: self.dest_dir.clone(),
            file_name: self.file_name.clone(),
            server_file_name: None,
            part_path: Some(self.part_path.clone()),
            downloaded: self.segments.iter().map(|s| s.done).sum(),
            total: self.total_len,
            estimated_total: None,
            duration_secs: None,
            downloaded_duration_secs: None,
            // The store has no clock: a job rebuilt from a row has no rate until a live handle
            // reads one (ADR-0039).
            speed: 0,
            speed_limit: self.speed_limit,
            priority: self.priority,
            created_at: self.created_at,
            last_activated: self.last_activated,
            started_at: self.started_at,
            completed_at: self.completed_at,
            detail: self.state_detail.clone(),
            // A notice is runtime only: a row rebuilt from the store has none until a live
            // collapse sets it on the actor (ADR-0077).
            notice: None,
            referer,
            origin_page: self.origin_page.clone(),
            segments: segments::telemetry(&self.segments, running),
            connections,
        }
    }
}

#[allow(dead_code)]
enum Command {
    Insert(Box<StoredJob>, Sender<Result<(), DownloadError>>),
    SetState {
        id: String,
        state: JobState,
        detail: Option<String>,
        completed_at: Option<i64>,
        reply: Sender<Result<(), DownloadError>>,
    },
    SetActivity {
        id: String,
        last_activated: i64,
        started_at: Option<i64>,
        reply: Sender<Result<(), DownloadError>>,
    },
    Checkpoint {
        id: String,
        segments: Vec<StoredSegment>,
        reply: Sender<Result<(), DownloadError>>,
    },
    UpdateUrl {
        id: String,
        url: String,
        headers: Vec<(String, String)>,
        reply: Sender<Result<(), DownloadError>>,
    },
    SetSpeedLimit {
        id: String,
        speed_limit: Option<u64>,
        reply: Sender<Result<(), DownloadError>>,
    },
    /// Where the job's bytes will live, after the file-info dialog's Start (P-37).
    SetLocation {
        id: String,
        dest_dir: String,
        part_path: String,
        file_name: String,
        checksum: Option<(String, String)>,
        reply: Sender<Result<(), DownloadError>>,
    },
    /// The size and range support a transfer's first response taught a dialog-time job.
    SetSourceFacts {
        id: String,
        total_len: Option<u64>,
        accepts_ranges: Option<bool>,
        reply: Sender<Result<(), DownloadError>>,
    },
    InsertSourceHistory {
        job_id: String,
        at: i64,
        host: String,
        reason: Option<String>,
        reply: Sender<Result<(), DownloadError>>,
    },
    LoadSourceHistory {
        job_id: String,
        reply: Sender<Result<Vec<SourceHistoryEntry>, DownloadError>>,
    },
    SaveRequestContext {
        job_id: String,
        context: StoredRequestContext,
        reply: Sender<Result<(), DownloadError>>,
    },
    DeleteRequestContext(String, Sender<Result<(), DownloadError>>),
    SetSetting {
        key: String,
        value: String,
        reply: Sender<Result<(), DownloadError>>,
    },
    GetSetting {
        key: String,
        reply: Sender<Result<Option<String>, DownloadError>>,
    },
    AllSettings(Sender<Result<Vec<(String, String)>, DownloadError>>),
    LoadAll(Sender<Result<Vec<StoredJob>, DownloadError>>),
    DeleteJob {
        id: String,
        reply: Sender<Result<Option<StoredJob>, DownloadError>>,
    },
    Close(Sender<()>),
}

/// Handle to the persister actor. Clones send commands to the same SQLite owner.
#[derive(Clone, Debug)]
pub(crate) struct Store {
    tx: Sender<Command>,
}

/// Owns the persister thread's join handle so shutdown can close and reap it deterministically.
#[allow(dead_code)]
pub(crate) struct StoreOwner {
    store: Store,
    thread: Option<JoinHandle<()>>,
}

impl StoreOwner {
    pub fn open(data_dir: &Path) -> Result<Self, DownloadError> {
        std::fs::create_dir_all(data_dir).map_err(io_error)?;
        let db_path = super::Engine::database_path(data_dir);
        let (tx, rx) = mpsc::channel();
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = thread::Builder::new()
            .name("anchor-sqlite-persister".into())
            .spawn(move || persister_main(db_path, rx, ready_tx))
            .map_err(io_error)?;
        ready_rx
            .recv()
            .map_err(|e| DownloadError::Io(format!("persister startup failed: {e}")))??;
        Ok(Self {
            store: Store { tx },
            thread: Some(thread),
        })
    }

    pub fn store(&self) -> Store {
        self.store.clone()
    }

    #[allow(dead_code)]
    pub fn close(mut self) {
        let (tx, rx) = mpsc::channel();
        if self.store.tx.send(Command::Close(tx)).is_ok() {
            let _ = rx.recv();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Store {
    pub fn load_all(&self) -> Result<Vec<StoredJob>, DownloadError> {
        self.request(Command::LoadAll)
    }

    pub fn insert(&self, job: StoredJob) -> Result<(), DownloadError> {
        self.request(|reply| Command::Insert(Box::new(job), reply))
    }

    pub fn set_state(
        &self,
        id: &str,
        state: JobState,
        detail: Option<String>,
        completed_at: Option<i64>,
    ) -> Result<(), DownloadError> {
        let id = id.to_owned();
        self.request(|reply| Command::SetState {
            id,
            state,
            detail,
            completed_at,
            reply,
        })
    }

    pub fn checkpoint(&self, id: &str, segments: Vec<StoredSegment>) -> Result<(), DownloadError> {
        let id = id.to_owned();
        self.request(|reply| Command::Checkpoint {
            id,
            segments,
            reply,
        })
    }

    /// Records the last start/resume and the first start time ("last try date").
    pub fn set_activity(
        &self,
        id: &str,
        last_activated: i64,
        started_at: Option<i64>,
    ) -> Result<(), DownloadError> {
        let id = id.to_owned();
        self.request(|reply| Command::SetActivity {
            id,
            last_activated,
            started_at,
            reply,
        })
    }

    /// Persists one job's runtime speed limit (`None` = no limit, ADR-0015).
    pub fn set_speed_limit(&self, id: &str, speed_limit: Option<u64>) -> Result<(), DownloadError> {
        let id = id.to_owned();
        self.request(|reply| Command::SetSpeedLimit {
            id,
            speed_limit,
            reply,
        })
    }

    /// Where the job's bytes will live after the dialog's Start (P-37): the chosen folder and
    /// name, the part file's path after a move, and the chosen checksum.
    pub fn set_location(
        &self,
        id: &str,
        dest_dir: &Path,
        part_path: &Path,
        file_name: &str,
        checksum: Option<(String, String)>,
    ) -> Result<(), DownloadError> {
        self.request(|reply| Command::SetLocation {
            id: id.to_owned(),
            dest_dir: dest_dir.to_string_lossy().into_owned(),
            part_path: part_path.to_string_lossy().into_owned(),
            file_name: file_name.to_owned(),
            checksum,
            reply,
        })
    }

    /// The size and range support a transfer's first response taught a dialog-time job (P-37).
    pub fn set_source_facts(
        &self,
        id: &str,
        total_len: Option<u64>,
        accepts_ranges: Option<bool>,
    ) -> Result<(), DownloadError> {
        self.request(|reply| Command::SetSourceFacts {
            id: id.to_owned(),
            total_len,
            accepts_ranges,
            reply,
        })
    }

    pub fn update_url(
        &self,
        id: &str,
        url: &str,
        headers: &[(String, String)],
    ) -> Result<(), DownloadError> {
        let id = id.to_owned();
        let url = url.to_owned();
        let headers = headers.to_vec();
        self.request(|reply| Command::UpdateUrl {
            id,
            url,
            headers,
            reply,
        })
    }

    pub fn insert_source_history(
        &self,
        job_id: &str,
        at: i64,
        host: &str,
        reason: Option<&str>,
    ) -> Result<(), DownloadError> {
        let job_id = job_id.to_owned();
        let host = host.to_owned();
        let reason = reason.map(|r| r.to_owned());
        self.request(|reply| Command::InsertSourceHistory {
            job_id,
            at,
            host,
            reason,
            reply,
        })
    }

    pub fn load_source_history(
        &self,
        job_id: &str,
    ) -> Result<Vec<SourceHistoryEntry>, DownloadError> {
        let job_id = job_id.to_owned();
        self.request(|reply| Command::LoadSourceHistory { job_id, reply })
    }

    pub fn save_request_context(
        &self,
        job_id: &str,
        context: StoredRequestContext,
    ) -> Result<(), DownloadError> {
        let job_id = job_id.to_owned();
        self.request(|reply| Command::SaveRequestContext {
            job_id,
            context,
            reply,
        })
    }

    pub fn delete_request_context(&self, id: &str) -> Result<(), DownloadError> {
        let id = id.to_owned();
        self.request(|reply| Command::DeleteRequestContext(id, reply))
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), DownloadError> {
        let key = key.to_owned();
        let value = value.to_owned();
        self.request(|reply| Command::SetSetting { key, value, reply })
    }

    pub fn get_setting(&self, key: &str) -> Result<Option<String>, DownloadError> {
        let key = key.to_owned();
        self.request(|reply| Command::GetSetting { key, reply })
    }

    /// Every persisted setting as `(key, value)` pairs, for startup loading (ADR-0013).
    pub fn all_settings(&self) -> Result<Vec<(String, String)>, DownloadError> {
        self.request(Command::AllSettings)
    }

    pub fn delete_job(&self, id: &str) -> Result<Option<StoredJob>, DownloadError> {
        let id = id.to_owned();
        self.request(|reply| Command::DeleteJob { id, reply })
    }

    fn request<T>(
        &self,
        make: impl FnOnce(Sender<Result<T, DownloadError>>) -> Command,
    ) -> Result<T, DownloadError> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(make(tx))
            .map_err(|e| DownloadError::Io(format!("persister stopped: {e}")))?;
        rx.recv()
            .map_err(|e| DownloadError::Io(format!("persister reply lost: {e}")))?
    }
}

fn persister_main(path: PathBuf, rx: Receiver<Command>, ready: Sender<Result<(), DownloadError>>) {
    let conn = match Connection::open(path).and_then(|conn| {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        migrate(&conn)?;
        Ok(conn)
    }) {
        Ok(conn) => {
            let _ = ready.send(Ok(()));
            conn
        }
        Err(err) => {
            let _ = ready.send(Err(DownloadError::Io(format!("SQLite startup: {err}"))));
            return;
        }
    };

    while let Ok(command) = rx.recv() {
        match command {
            Command::Insert(job, reply) => {
                let _ = reply.send(insert_job(&conn, &job));
            }
            Command::SetState {
                id,
                state,
                detail,
                completed_at,
                reply,
            } => {
                let _ = reply.send(set_state(
                    &conn,
                    &id,
                    state,
                    detail.as_deref(),
                    completed_at,
                ));
            }
            Command::SetActivity {
                id,
                last_activated,
                started_at,
                reply,
            } => {
                let _ = reply.send(set_activity(&conn, &id, last_activated, started_at));
            }
            Command::Checkpoint {
                id,
                segments,
                reply,
            } => {
                let _ = reply.send(checkpoint(&conn, &id, &segments));
            }
            Command::UpdateUrl {
                id,
                url,
                headers,
                reply,
            } => {
                let _ = reply.send(update_url(&conn, &id, &url, &headers));
            }
            Command::SetSpeedLimit {
                id,
                speed_limit,
                reply,
            } => {
                let limit = speed_limit.map(u64_to_i64).transpose();
                let res = match limit {
                    Ok(limit) => conn
                        .execute(
                            "UPDATE jobs SET speed_limit=?2 WHERE id=?1",
                            params![&id, limit],
                        )
                        .map(|_| ())
                        .map_err(sql_error),
                    Err(err) => Err(err),
                };
                let _ = reply.send(res);
            }
            Command::SetLocation {
                id,
                dest_dir,
                part_path,
                file_name,
                checksum,
                reply,
            } => {
                let (algo, hex) = match &checksum {
                    Some((a, h)) => (Some(a.as_str()), Some(h.as_str())),
                    None => (None, None),
                };
                let res = conn
                    .execute(
                        "UPDATE jobs SET dest_dir=?2, part_path=?3, file_name=?4,
                         checksum_algo=?5, checksum_hex=?6 WHERE id=?1",
                        params![&id, dest_dir, part_path, file_name, algo, hex],
                    )
                    .map(|_| ())
                    .map_err(sql_error);
                let _ = reply.send(res);
            }
            Command::SetSourceFacts {
                id,
                total_len,
                accepts_ranges,
                reply,
            } => {
                let total = total_len.map(u64_to_i64).transpose();
                let res = match total {
                    Ok(total) => conn
                        .execute(
                            "UPDATE jobs SET total_len=?2, accepts_ranges=?3 WHERE id=?1",
                            params![&id, total, accepts_ranges.map(i64::from)],
                        )
                        .map(|_| ())
                        .map_err(sql_error),
                    Err(err) => Err(err),
                };
                let _ = reply.send(res);
            }
            Command::InsertSourceHistory {
                job_id,
                at,
                host,
                reason,
                reply,
            } => {
                let _ = reply.send(insert_source_history(
                    &conn,
                    &job_id,
                    at,
                    &host,
                    reason.as_deref(),
                ));
            }
            Command::LoadSourceHistory { job_id, reply } => {
                let _ = reply.send(load_source_history(&conn, &job_id));
            }
            Command::SaveRequestContext {
                job_id,
                context,
                reply,
            } => {
                let _ = reply.send(save_request_context(&conn, &job_id, &context));
            }
            Command::DeleteRequestContext(id, reply) => {
                let _ = reply.send(
                    conn.execute("DELETE FROM request_context WHERE job_id = ?1", [&id])
                        .map(|_| ())
                        .map_err(sql_error),
                );
            }
            Command::SetSetting { key, value, reply } => {
                let res = conn
                    .execute(
                        "INSERT INTO settings (key, value) VALUES (?1, ?2)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![&key, &value],
                    )
                    .map(|_| ())
                    .map_err(sql_error);
                let _ = reply.send(res);
            }
            Command::GetSetting { key, reply } => {
                let res = conn
                    .query_row(
                        "SELECT value FROM settings WHERE key = ?1",
                        params![&key],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(sql_error);
                let _ = reply.send(res);
            }
            Command::AllSettings(reply) => {
                let res = (|| -> Result<Vec<(String, String)>, DownloadError> {
                    let mut stmt = conn
                        .prepare("SELECT key, value FROM settings")
                        .map_err(sql_error)?;
                    let rows = stmt
                        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                        .map_err(sql_error)?;
                    let mut out = Vec::new();
                    for row in rows {
                        out.push(row.map_err(sql_error)?);
                    }
                    Ok(out)
                })();
                let _ = reply.send(res);
            }
            Command::LoadAll(reply) => {
                let _ = reply.send(load_all(&conn));
            }
            Command::DeleteJob { id, reply } => {
                let _ = reply.send(delete_job(&conn, &id));
            }
            Command::Close(reply) => {
                let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
                let _ = reply.send(());
                break;
            }
        }
    }
}
