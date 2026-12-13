//! SQLite queries and value conversions used by the persistence actor.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::{DownloadError, FailKind, JobState, Priority, SourceHistoryEntry};

use super::{SCHEMA_VERSION, StoredJob, StoredRequestContext, StoredSegment};

pub(super) fn insert_job(conn: &Connection, job: &StoredJob) -> Result<(), DownloadError> {
    let tx = conn.unchecked_transaction().map_err(sql_error)?;
    let (checksum_algo, checksum_hex) = match &job.checksum {
        Some((a, h)) => (Some(a.as_str()), Some(h.as_str())),
        None => (None, None),
    };
    tx.execute(
        "INSERT INTO jobs (id,url,original_url,dest_dir,file_name,part_path,total_len,etag,
         last_modified,accepts_ranges,state,state_detail,checksum_algo,checksum_hex,speed_limit,priority,created_at,completed_at,schema_ver,last_activated,started_at,origin_page)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
        params![
            job.id,
            job.url,
            job.original_url,
            job.dest_dir.to_string_lossy(),
            job.file_name,
            job.part_path.to_string_lossy(),
            job.total_len.map(u64_to_i64).transpose()?,
            job.etag,
            job.last_modified,
            job.accepts_ranges.map(i64::from),
            state_to_db(job.state),
            job.state_detail,
            checksum_algo,
            checksum_hex,
            job.speed_limit.map(u64_to_i64).transpose()?,
            job.priority as i64,
            job.created_at,
            job.completed_at,
            SCHEMA_VERSION,
            job.last_activated,
            job.started_at,
            job.origin_page,
        ],
    )
    .map_err(sql_error)?;
    for segment in &job.segments {
        insert_segment(&tx, &job.id, *segment)?;
    }
    tx.commit().map_err(sql_error)
}

pub(super) fn set_state(
    conn: &Connection,
    id: &str,
    state: JobState,
    detail: Option<&str>,
    completed_at: Option<i64>,
) -> Result<(), DownloadError> {
    conn.execute(
        "UPDATE jobs SET state=?2,state_detail=?3,completed_at=?4 WHERE id=?1",
        params![id, state_to_db(state), detail, completed_at],
    )
    .map(|_| ())
    .map_err(sql_error)
}

pub(super) fn set_activity(
    conn: &Connection,
    id: &str,
    last_activated: i64,
    started_at: Option<i64>,
) -> Result<(), DownloadError> {
    conn.execute(
        "UPDATE jobs SET last_activated=?2,started_at=?3 WHERE id=?1",
        params![id, last_activated, started_at],
    )
    .map(|_| ())
    .map_err(sql_error)
}

pub(super) fn checkpoint(
    conn: &Connection,
    id: &str,
    segments: &[StoredSegment],
) -> Result<(), DownloadError> {
    let tx = conn.unchecked_transaction().map_err(sql_error)?;
    tx.execute("DELETE FROM segments WHERE job_id=?1", [id])
        .map_err(sql_error)?;
    for segment in segments {
        insert_segment(&tx, id, *segment)?;
    }
    tx.commit().map_err(sql_error)
}

pub(super) fn update_url(
    conn: &Connection,
    id: &str,
    url: &str,
    headers: &[(String, String)],
) -> Result<(), DownloadError> {
    let tx = conn.unchecked_transaction().map_err(sql_error)?;
    tx.execute("UPDATE jobs SET url=?2 WHERE id=?1", params![id, url])
        .map_err(sql_error)?;
    if !headers.is_empty() {
        let headers_json = serde_json::to_string(headers)
            .map_err(|e| DownloadError::Io(format!("serialize headers: {e}")))?;
        tx.execute(
            "INSERT INTO request_context (job_id, headers_json) VALUES (?1, ?2)
             ON CONFLICT(job_id) DO UPDATE SET headers_json=excluded.headers_json",
            params![id, headers_json],
        )
        .map_err(sql_error)?;
    }
    tx.commit().map_err(sql_error)
}

pub(super) fn insert_source_history(
    conn: &Connection,
    job_id: &str,
    at: i64,
    host: &str,
    reason: Option<&str>,
) -> Result<(), DownloadError> {
    conn.execute(
        "INSERT INTO source_history (job_id, at, host, reason) VALUES (?1, ?2, ?3, ?4)",
        params![job_id, at, host, reason],
    )
    .map(|_| ())
    .map_err(sql_error)
}

pub(super) fn load_source_history(
    conn: &Connection,
    job_id: &str,
) -> Result<Vec<SourceHistoryEntry>, DownloadError> {
    let mut stmt = conn
        .prepare(
            "SELECT job_id, at, host, reason FROM source_history WHERE job_id=?1 ORDER BY at ASC",
        )
        .map_err(sql_error)?;
    let rows = stmt
        .query_map([job_id], |r| {
            Ok(SourceHistoryEntry {
                job_id: r.get(0)?,
                at: r.get(1)?,
                host: r.get(2)?,
                reason: r.get(3)?,
            })
        })
        .map_err(sql_error)?;
    let entries: Vec<SourceHistoryEntry> =
        rows.collect::<rusqlite::Result<_>>().map_err(sql_error)?;
    Ok(entries)
}

pub(super) fn save_request_context(
    conn: &Connection,
    job_id: &str,
    ctx: &StoredRequestContext,
) -> Result<(), DownloadError> {
    if ctx.headers.is_empty()
        && ctx.prior_headers.is_empty()
        && ctx.post_data.is_none()
        && ctx.post_content_type.is_none()
        && ctx.prior_post_data.is_none()
        && ctx.prior_post_content_type.is_none()
    {
        return conn
            .execute("DELETE FROM request_context WHERE job_id=?1", [job_id])
            .map(|_| ())
            .map_err(sql_error);
    }
    let headers_json = (!ctx.headers.is_empty())
        .then(|| serde_json::to_string(&ctx.headers))
        .transpose()
        .map_err(|e| DownloadError::Io(format!("serialize headers: {e}")))?;
    let prior_headers_json = (!ctx.prior_headers.is_empty())
        .then(|| serde_json::to_string(&ctx.prior_headers))
        .transpose()
        .map_err(|e| DownloadError::Io(format!("serialize prior headers: {e}")))?;
    conn.execute(
        "INSERT INTO request_context (
             job_id, headers_json, prior_headers_json,
             post_data, post_content_type, prior_post_data, prior_post_content_type
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(job_id) DO UPDATE SET
             headers_json=excluded.headers_json,
             prior_headers_json=excluded.prior_headers_json,
             post_data=excluded.post_data,
             post_content_type=excluded.post_content_type,
             prior_post_data=excluded.prior_post_data,
             prior_post_content_type=excluded.prior_post_content_type",
        params![
            job_id,
            headers_json,
            prior_headers_json,
            ctx.post_data,
            ctx.post_content_type,
            ctx.prior_post_data,
            ctx.prior_post_content_type,
        ],
    )
    .map(|_| ())
    .map_err(sql_error)
}

fn load_request_context(conn: &Connection, job: &mut StoredJob) {
    type RawContext = (
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    if let Ok(Some((
        headers_json,
        prior_headers_json,
        post_data,
        post_content_type,
        prior_post_data,
        prior_post_content_type,
    ))) = conn
        .query_row(
            "SELECT headers_json, prior_headers_json, post_data, post_content_type,
                    prior_post_data, prior_post_content_type
             FROM request_context WHERE job_id=?1",
            [&job.id],
            |r| -> rusqlite::Result<RawContext> {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()
    {
        if let Some(json) = headers_json
            && let Ok(parsed) = serde_json::from_str::<Vec<(String, String)>>(&json)
        {
            job.headers = parsed;
        }
        if let Some(json) = prior_headers_json
            && let Ok(parsed) = serde_json::from_str::<Vec<(String, String)>>(&json)
        {
            job.prior_headers = parsed;
        }
        job.post_data = post_data;
        job.post_content_type = post_content_type;
        job.prior_post_data = prior_post_data;
        job.prior_post_content_type = prior_post_content_type;
    }
}

fn insert_segment(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    segment: StoredSegment,
) -> Result<(), DownloadError> {
    tx.execute(
        "INSERT INTO segments(job_id,start,\"end\",done) VALUES(?1,?2,?3,?4)",
        params![
            id,
            u64_to_i64(segment.start)?,
            u64_to_i64(segment.end)?,
            u64_to_i64(segment.done)?,
        ],
    )
    .map(|_| ())
    .map_err(sql_error)
}

pub(super) fn load_all(conn: &Connection) -> Result<Vec<StoredJob>, DownloadError> {
    let mut stmt = conn
        .prepare(
            "SELECT id,url,original_url,dest_dir,file_name,part_path,total_len,etag,
             last_modified,accepts_ranges,state,state_detail,created_at,completed_at,
             checksum_algo,checksum_hex,speed_limit,priority,last_activated,started_at,origin_page
             FROM jobs ORDER BY created_at,id",
        )
        .map_err(sql_error)?;
    let rows = stmt
        .query_map([], |r| {
            let algo: Option<String> = r.get(14)?;
            let hex: Option<String> = r.get(15)?;
            let checksum = match (algo, hex) {
                (Some(a), Some(h)) => Some((a, h)),
                _ => None,
            };
            let speed_limit = r
                .get::<_, Option<i64>>(16)?
                .map(i64_to_u64)
                .transpose()
                .map_err(to_sql_conversion)?;
            let priority_int: Option<i64> = r.get(17)?;
            let priority = match priority_int {
                Some(0) => Priority::Low,
                Some(2) => Priority::High,
                _ => Priority::Normal,
            };
            Ok(StoredJob {
                id: r.get(0)?,
                url: r.get(1)?,
                original_url: r.get(2)?,
                dest_dir: PathBuf::from(r.get::<_, String>(3)?),
                file_name: r.get(4)?,
                part_path: PathBuf::from(r.get::<_, String>(5)?),
                total_len: r
                    .get::<_, Option<i64>>(6)?
                    .map(i64_to_u64)
                    .transpose()
                    .map_err(to_sql_conversion)?,
                etag: r.get(7)?,
                last_modified: r.get(8)?,
                accepts_ranges: r.get::<_, Option<i64>>(9)?.map(|v| v != 0),
                checksum,
                speed_limit,
                priority,
                state: state_from_db(&r.get::<_, String>(10)?),
                state_detail: r.get(11)?,
                created_at: r.get(12)?,
                completed_at: r.get(13)?,
                last_activated: r.get(18)?,
                started_at: r.get(19)?,
                segments: Vec::new(),
                connections: Vec::new(),
                headers: Vec::new(),
                prior_headers: Vec::new(),
                post_data: None,
                post_content_type: None,
                prior_post_data: None,
                prior_post_content_type: None,
                origin_page: r.get(20)?,
            })
        })
        .map_err(sql_error)?;
    let mut jobs: Vec<StoredJob> = rows.collect::<rusqlite::Result<_>>().map_err(sql_error)?;
    for job in &mut jobs {
        let mut segments = conn
            .prepare("SELECT start,\"end\",done FROM segments WHERE job_id=?1 ORDER BY start")
            .map_err(sql_error)?;
        job.segments = segments
            .query_map([&job.id], |r| {
                Ok(StoredSegment::from_row(
                    i64_to_u64(r.get(0)?).map_err(to_sql_conversion)?,
                    i64_to_u64(r.get(1)?).map_err(to_sql_conversion)?,
                    i64_to_u64(r.get(2)?).map_err(to_sql_conversion)?,
                ))
            })
            .map_err(sql_error)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql_error)?;
        load_request_context(conn, job);
    }
    Ok(jobs)
}

fn state_to_db(state: JobState) -> &'static str {
    match state {
        JobState::Queued => "Queued",
        JobState::Probing => "Probing",
        JobState::Downloading => "Downloading",
        JobState::Pausing => "Pausing",
        JobState::Paused => "Paused",
        JobState::Verifying => "Verifying",
        JobState::NeedsRestart => "NeedsRestart",
        JobState::Completed => "Completed",
        JobState::Failed(_) => "Failed",
        JobState::Cancelled => "Cancelled",
    }
}

fn state_from_db(state: &str) -> JobState {
    match state {
        "Queued" => JobState::Queued,
        "Probing" => JobState::Probing,
        "Downloading" | "Verifying" => JobState::Downloading,
        "Pausing" | "Paused" => JobState::Paused,
        "NeedsRefresh" => JobState::Failed(FailKind::SourceChanged),
        "NeedsRestart" => JobState::NeedsRestart,
        "Completed" => JobState::Completed,
        "Cancelled" => JobState::Cancelled,
        "Failed" => JobState::Failed(FailKind::Io),
        _ => JobState::Failed(FailKind::Io),
    }
}

#[allow(dead_code)]
fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

pub(super) fn u64_to_i64(value: u64) -> Result<i64, DownloadError> {
    i64::try_from(value).map_err(|_| DownloadError::Io("value exceeds SQLite INTEGER range".into()))
}

fn i64_to_u64(value: i64) -> Result<u64, std::num::TryFromIntError> {
    u64::try_from(value)
}

fn to_sql_conversion(err: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Integer,
        Box::new(std::io::Error::other(err.to_string())),
    )
}

pub(super) fn io_error(err: std::io::Error) -> DownloadError {
    DownloadError::Io(err.to_string())
}

pub(super) fn sql_error(err: rusqlite::Error) -> DownloadError {
    DownloadError::Io(format!("SQLite: {err}"))
}

fn load_job(conn: &Connection, id: &str) -> Result<Option<StoredJob>, DownloadError> {
    let mut stmt = conn
        .prepare(
            "SELECT id,url,original_url,dest_dir,file_name,part_path,total_len,etag,
             last_modified,accepts_ranges,state,state_detail,created_at,completed_at,
             checksum_algo,checksum_hex,speed_limit,priority,last_activated,started_at,origin_page
             FROM jobs WHERE id=?1",
        )
        .map_err(sql_error)?;
    let mut rows = stmt
        .query_map([id], |r| {
            let algo: Option<String> = r.get(14)?;
            let hex: Option<String> = r.get(15)?;
            let checksum = match (algo, hex) {
                (Some(a), Some(h)) => Some((a, h)),
                _ => None,
            };
            let speed_limit = r
                .get::<_, Option<i64>>(16)?
                .map(i64_to_u64)
                .transpose()
                .map_err(to_sql_conversion)?;
            let priority_int: Option<i64> = r.get(17)?;
            let priority = match priority_int {
                Some(0) => Priority::Low,
                Some(2) => Priority::High,
                _ => Priority::Normal,
            };
            let state_str: String = r.get(10)?;
            let detail: Option<String> = r.get(11)?;
            let state = state_from_db(&state_str);
            let dest_dir_str: String = r.get(3)?;
            let part_path_str: String = r.get(5)?;
            Ok(StoredJob {
                id: r.get(0)?,
                url: r.get(1)?,
                original_url: r.get(2)?,
                dest_dir: PathBuf::from(dest_dir_str),
                file_name: r.get(4)?,
                part_path: PathBuf::from(part_path_str),
                total_len: r
                    .get::<_, Option<i64>>(6)?
                    .map(i64_to_u64)
                    .transpose()
                    .map_err(to_sql_conversion)?,
                etag: r.get(7)?,
                last_modified: r.get(8)?,
                accepts_ranges: r.get::<_, Option<i64>>(9)?.map(|v| v != 0),
                state,
                state_detail: detail,
                created_at: r.get(12)?,
                completed_at: r.get(13)?,
                last_activated: r.get(18)?,
                started_at: r.get(19)?,
                checksum,
                speed_limit,
                priority,
                segments: Vec::new(),
                connections: Vec::new(),
                headers: Vec::new(),
                prior_headers: Vec::new(),
                post_data: None,
                post_content_type: None,
                prior_post_data: None,
                prior_post_content_type: None,
                origin_page: r.get(20)?,
            })
        })
        .map_err(sql_error)?;

    match rows.next() {
        Some(Ok(mut job)) => {
            load_request_context(conn, &mut job);
            Ok(Some(job))
        }
        Some(Err(e)) => Err(sql_error(e)),
        None => Ok(None),
    }
}

pub(super) fn delete_job(conn: &Connection, id: &str) -> Result<Option<StoredJob>, DownloadError> {
    let job = load_job(conn, id)?;
    if job.is_some() {
        let tx = conn.unchecked_transaction().map_err(sql_error)?;
        tx.execute("DELETE FROM source_history WHERE job_id=?1", [id])
            .map_err(sql_error)?;
        tx.execute("DELETE FROM jobs WHERE id=?1", [id])
            .map_err(sql_error)?;
        tx.commit().map_err(sql_error)?;
    }
    Ok(job)
}
