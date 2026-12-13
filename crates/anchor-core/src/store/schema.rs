//! SQLite schema creation and legacy migration rules.

use rusqlite::{Connection, OptionalExtension};

use super::SCHEMA_VERSION;

pub(super) fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    // A pre-M2 database may contain the plan's original jobs/segments tables, with no
    // schema version. Use a separate meta table so we can migrate that shape without
    // ALTERing a user's existing `jobs` table.
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_meta (
             key TEXT PRIMARY KEY,
             value INTEGER NOT NULL
         );",
    )?;
    let version: i64 = conn
        .query_row(
            "SELECT value FROM schema_meta WHERE key='schema_version'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0);
    if version > SCHEMA_VERSION {
        return Err(rusqlite::Error::InvalidQuery);
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS jobs (
            id TEXT PRIMARY KEY,
            url TEXT NOT NULL,
            original_url TEXT NOT NULL,
            dest_dir TEXT NOT NULL,
            file_name TEXT NOT NULL,
            part_path TEXT NOT NULL,
            total_len INTEGER,
            etag TEXT,
            last_modified TEXT,
            accepts_ranges INTEGER,
            state TEXT NOT NULL,
            state_detail TEXT,
            category_id INTEGER,
            max_conns INTEGER,
            speed_limit INTEGER,
            priority INTEGER NOT NULL DEFAULT 1,
            checksum_algo TEXT,
            checksum_hex TEXT,
            created_at INTEGER NOT NULL,
            completed_at INTEGER,
            last_activated INTEGER NOT NULL DEFAULT 0,
            started_at INTEGER,
            origin_page TEXT,
            schema_ver INTEGER NOT NULL DEFAULT 1
        );
        CREATE TABLE IF NOT EXISTS segments (
            job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
            start INTEGER NOT NULL,
            \"end\" INTEGER NOT NULL,
            done INTEGER NOT NULL,
            PRIMARY KEY (job_id, start)
        );
        CREATE TABLE IF NOT EXISTS request_context (
            job_id TEXT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
            referrer TEXT,
            user_agent TEXT,
            headers_json TEXT,
            cookies TEXT,
            prior_headers_json TEXT,
            post_data TEXT,
            post_content_type TEXT,
            prior_post_data TEXT,
            prior_post_content_type TEXT
        );
        CREATE TABLE IF NOT EXISTS source_history (
            job_id TEXT NOT NULL,
            at INTEGER NOT NULL,
            host TEXT NOT NULL,
            reason TEXT
        );
        CREATE TABLE IF NOT EXISTS settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );",
    )?;

    // Upgrade the fixture / legacy user database whose jobs table predates `schema_ver`.
    let has_schema_ver: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='schema_ver')",
        [],
        |r| r.get(0),
    )?;
    if !has_schema_ver {
        conn.execute_batch("ALTER TABLE jobs ADD COLUMN schema_ver INTEGER NOT NULL DEFAULT 1;")?;
    }
    let has_priority: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='priority')",
        [],
        |r| r.get(0),
    )?;
    if !has_priority {
        conn.execute_batch("ALTER TABLE jobs ADD COLUMN priority INTEGER NOT NULL DEFAULT 1;")?;
    }
    let has_last_activated: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='last_activated')",
        [],
        |r| r.get(0),
    )?;
    if !has_last_activated {
        // Existing rows get their creation time as the best available "last try date".
        conn.execute_batch(
            "ALTER TABLE jobs ADD COLUMN last_activated INTEGER NOT NULL DEFAULT 0;
             UPDATE jobs SET last_activated = created_at WHERE last_activated = 0;",
        )?;
    }
    let has_started_at: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='started_at')",
        [],
        |r| r.get(0),
    )?;
    if !has_started_at {
        conn.execute_batch(
            "ALTER TABLE jobs ADD COLUMN started_at INTEGER;
             UPDATE jobs SET started_at = created_at WHERE completed_at IS NOT NULL;",
        )?;
    }
    // The page a browser capture came from, kept with the job so "Refresh download address" can
    // reopen it.
    let has_origin_page: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('jobs') WHERE name='origin_page')",
        [],
        |r| r.get(0),
    )?;
    if !has_origin_page {
        // A job whose request context kept a Referer already has a usable page to reopen.
        conn.execute_batch(
            "ALTER TABLE jobs ADD COLUMN origin_page TEXT;
             UPDATE jobs SET origin_page = (
                 SELECT referrer FROM request_context rc WHERE rc.job_id = jobs.id
             ) WHERE origin_page IS NULL;",
        )?;
    }
    for col in [
        "prior_headers_json",
        "post_data",
        "post_content_type",
        "prior_post_data",
        "prior_post_content_type",
    ] {
        let has_col: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('request_context') WHERE name=?1)",
            [col],
            |r| r.get(0),
        )?;
        if !has_col {
            conn.execute_batch(&format!(
                "ALTER TABLE request_context ADD COLUMN {col} TEXT;"
            ))?;
        }
    }
    conn.execute(
        "INSERT INTO schema_meta(key, value) VALUES('schema_version', ?1)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        [SCHEMA_VERSION],
    )?;
    Ok(())
}
