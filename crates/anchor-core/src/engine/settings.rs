//! Persistent settings and the live knobs they feed (ADR-0013, plan 5, SET1).

use super::*;

impl Engine {
    /// Stores a persistent setting in the database and applies it to the live knobs when it
    /// names a value the engine owns (plan 5, set1; ADR-0013). Unknown keys are kept for the
    /// clients and ignored here — the settings table is intentionally open-ended.
    pub async fn set_setting(&self, key: &str, value: &str) -> Result<(), DownloadError> {
        if let Some(store) = &self.store {
            store.set_setting(key, value)?;
            self.apply_live_setting(key, value);
            if key == settings_keys::MAX_CONCURRENT_JOBS {
                // A lowered limit bites immediately (plan 4.9; owner call 2026-10-16).
                self.enforce_concurrent_limit().await;
            }
            Ok(())
        } else {
            Err(DownloadError::Io("no persistent store configured".into()))
        }
    }

    /// Copies a persisted setting into the live knobs; unknown keys are ignored.
    fn apply_live_setting(&self, key: &str, value: &str) {
        let parsed = value.trim().parse::<usize>();
        match key {
            settings_keys::MAX_CONNS_PER_FILE => {
                if let Ok(v) = parsed {
                    self.knobs.set_max_conns_per_file(v);
                }
            }
            settings_keys::MAX_CONCURRENT_JOBS => {
                if let Ok(v) = parsed {
                    self.knobs.set_max_concurrent_jobs(v);
                }
            }
            settings_keys::GLOBAL_MAX_CONNS => {
                if let Ok(v) = parsed {
                    self.knobs.set_global_max_conns(v);
                }
            }
            settings_keys::SPEED_LIMIT_GLOBAL => {
                if let Ok(v) = value.trim().parse::<u64>() {
                    self.global_limiter.set_rate(v);
                }
            }
            _ => {}
        }
    }

    /// Loads every persisted setting into the live knobs. Called once by `Engine::open`.
    pub(crate) fn load_persisted_settings(&self) -> Result<(), DownloadError> {
        let Some(store) = &self.store else {
            return Ok(());
        };
        for (key, value) in store.all_settings()? {
            self.apply_live_setting(&key, &value);
        }
        Ok(())
    }

    /// Reads a persistent setting from the database (plan 5, set1).
    pub async fn get_setting(&self, key: &str) -> Result<Option<String>, DownloadError> {
        if let Some(store) = &self.store {
            store.get_setting(key)
        } else {
            Err(DownloadError::Io("no persistent store configured".into()))
        }
    }
}

/// Reads one persisted setting straight from the database, with no engine in the picture.
///
/// The host decides whether this run keeps a debug log *before* `tracing` starts, and at that
/// point there is no engine yet — the settings table is the only source for the answer
/// (ADR-0013 decision 4). Best effort by design: a missing database, a missing row or an
/// unreadable file all mean `None`, because a diagnostic must never be able to stop the host.
pub fn read_persisted_setting(data_dir: &std::path::Path, key: &str) -> Option<String> {
    let db_path = Engine::database_path(data_dir);
    if !db_path.is_file() {
        return None;
    }
    // Read-write, not read-only: the store runs in WAL mode, and a read-only connection cannot
    // recover the log or create the shared-memory file when it is missing. Without CREATE, a
    // database that is not there is still an error rather than a new empty file.
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE;
    let conn = rusqlite::Connection::open_with_flags(&db_path, flags).ok()?;
    conn.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        rusqlite::params![key],
        |row| row.get::<_, String>(0),
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_persisted_setting_reads_back_without_an_engine() {
        let dir = tempfile::tempdir().expect("temp dir");
        let engine = Engine::open(EngineConfig::default(), dir.path())
            .await
            .expect("open engine");
        engine
            .set_setting(settings_keys::DEBUG_MODE, "1")
            .await
            .expect("store the setting");
        drop(engine);

        assert_eq!(
            read_persisted_setting(dir.path(), settings_keys::DEBUG_MODE),
            Some("1".to_string())
        );
        assert_eq!(read_persisted_setting(dir.path(), "never_written"), None);
        assert_eq!(
            read_persisted_setting(&dir.path().join("no-such-data-dir"), "debug_mode"),
            None,
            "a data directory without a database is not an error, just no answer"
        );
    }
}
