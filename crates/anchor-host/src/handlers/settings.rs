//! Settings actions and the persisted-value helpers they share.

use anchor_core::Engine;
use anchor_proto::{Response, ResponseData, SettingsDto};

use super::Dispatch;
use crate::HostError;

pub(crate) async fn get_settings(d: &Dispatch<'_>) -> Response {
    let Dispatch { id, engine, .. } = *d;
    match effective_settings(engine).await {
        Ok(settings) => Response::ok(id, ResponseData::Settings { settings }),
        Err(e) => Response::error(id, e.to_string()),
    }
}

pub(crate) async fn set_settings(d: &Dispatch<'_>, settings: &SettingsDto) -> Response {
    let Dispatch { id, engine, .. } = *d;
    tracing::info!(
        "IPC SetSettings: max_conns_per_file={}, max_concurrent_jobs={}, debug_mode={}",
        settings.max_conns_per_file,
        settings.max_concurrent_jobs,
        settings.debug_mode
    );
    match apply_settings(engine, settings).await {
        Ok(applied) => Response::ok(id, ResponseData::Settings { settings: applied }),
        Err(e) => Response::error(id, e.to_string()),
    }
}

/// Reads the effective settings: live engine knobs plus the persisted string settings
/// (ADR-0013). Missing rows fall back to the engine defaults.
async fn effective_settings(engine: &Engine) -> Result<SettingsDto, HostError> {
    let default_download_dir = persisted_default_dir(engine).await;
    let debug_mode = engine
        .get_setting(anchor_core::settings_keys::DEBUG_MODE)
        .await?
        .as_deref()
        .map(truthy)
        .unwrap_or(false);
    // Absent defaults to on so immediate-start probing starts automatically.
    let start_immediately = engine
        .get_setting(anchor_core::settings_keys::START_IMMEDIATELY)
        .await?
        .as_deref()
        .map(truthy)
        .unwrap_or(true);
    Ok(SettingsDto {
        max_conns_per_file: engine.max_conns_per_file(),
        max_concurrent_jobs: engine.max_concurrent_jobs(),
        default_download_dir,
        speed_limit_global: engine.global_speed_limit(),
        debug_mode,
        start_immediately,
    })
}

/// The persisted default download folder, when set and non-empty.
pub(super) async fn persisted_default_dir(engine: &Engine) -> Option<String> {
    engine
        .get_setting(anchor_core::settings_keys::DEFAULT_DOWNLOAD_DIR)
        .await
        .ok()
        .flatten()
        .filter(|d| !d.trim().is_empty())
}

/// Persists a settings update, applies it to the live engine, and returns the effective values.
async fn apply_settings(engine: &Engine, update: &SettingsDto) -> Result<SettingsDto, HostError> {
    use anchor_core::settings_keys as keys;
    engine
        .set_setting(
            keys::MAX_CONNS_PER_FILE,
            &update.max_conns_per_file.to_string(),
        )
        .await?;
    engine
        .set_setting(
            keys::MAX_CONCURRENT_JOBS,
            &update.max_concurrent_jobs.to_string(),
        )
        .await?;
    engine
        .set_setting(
            keys::DEFAULT_DOWNLOAD_DIR,
            update.default_download_dir.as_deref().unwrap_or("").trim(),
        )
        .await?;
    engine
        .set_setting(
            keys::SPEED_LIMIT_GLOBAL,
            &update.speed_limit_global.to_string(),
        )
        .await?;
    engine
        .set_setting(keys::DEBUG_MODE, if update.debug_mode { "1" } else { "0" })
        .await?;
    engine
        .set_setting(
            keys::START_IMMEDIATELY,
            if update.start_immediately { "1" } else { "0" },
        )
        .await?;
    effective_settings(engine).await
}

fn truthy(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true")
}
