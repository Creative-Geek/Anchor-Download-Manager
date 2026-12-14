//! Native Messaging (ADR-0012): the Chromium browsers' stdio bridge that forwards capture events
//! to the daemon's IPC socket, and the manifest registration that points a browser at it.

mod launcher;
mod manifest;

pub use self::launcher::{AppLauncher, SiblingAppLauncher};
pub use self::manifest::{
    FIREFOX_EXTENSION_ID, RegistrationReport, RegistrationTarget,
    register_native_messaging_manifest,
};

use anchor_proto::{DownloadPrompt, ProtoError};

use crate::{ConnectedClient, HostConfig, HostError, redact_url};

/// The deterministic 32-character extension ID for Chrome/Brave.
pub const PINNED_EXTENSION_ID: &str = "nnjfbcoggopecnmegalcbomeaoahcfag";

/// The handoff contract this host accepts. It is not the product version: an app-only release
/// leaves it alone, so an extension loaded from the previous app build is not reported as old.
/// Bump it with `EXTENSION_API` in the extension only when the handoff contract breaks.
pub const MIN_EXTENSION_API: u64 = 1;

/// Whether a handoff's contract version is new enough. A missing field means the first contract
/// (the field postdates the extension already loaded in people's browsers); a newer contract is
/// accepted because its fields are additive and an older host ignores them.
fn extension_api_ok(api: Option<u64>) -> bool {
    api.unwrap_or(1) >= MIN_EXTENSION_API
}

/// Connects to a running daemon and completes the hello handshake. Never spawns a daemon: a
/// native-messaging shim that finds none answers `app_unavailable` so Chrome downloads natively.
/// A spawn here amplified every connect failure during a click storm (BUG-6 round 2).
async fn connect_to_daemon(config: &HostConfig) -> Result<ConnectedClient, HostError> {
    if let Ok(mut client) = ConnectedClient::connect(&config.ipc_address, &config.auth_token).await
    {
        if client.hello().await.is_ok() {
            return Ok(client);
        }
    }

    Err(HostError::Auth("app_unavailable".into()))
}

/// How long a native-messaging bridge waits for another message after answering one.
const NM_IDLE_LINGER: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a handoff may take from nothing-running to queued: the app coming up, its daemon
/// answering, and a window attaching to take the prompt.
///
/// How long a cold handoff may take when starting the app, connecting to the daemon,
/// and attaching a window on a busy disk or behind an antivirus scan.
/// still answers: past it the bridge says `app_unavailable` and the browser keeps the download
/// (the extension never cancels without an accepted handoff).
pub const APP_START_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// How long the bridge holds a browser handoff waiting for the GUI to take the queued prompt.
/// The window is already attached when a prompt is queued, so this is a busy-dialog bound, not an
/// app-start bound. Past it the prompt is removed and the browser keeps the download (ADR-0116).
const HANDOFF_TAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// After the GUI takes the prompt, how long the bridge waits for the provisional job that the add
/// dialog creates when `start_immediately` is on. The job is normally there in well under a second;
/// this grace only covers a slow disk or a target check. A job that is still missing after the
/// grace does not undo the acceptance: the GUI already owns the dialog and accepted the download.
const HANDOFF_JOB_GRACE: std::time::Duration = std::time::Duration::from_secs(1);

/// How often the bridge asks again while the app it started comes up.
const APP_START_RETRY_PACE: std::time::Duration = std::time::Duration::from_millis(100);

/// Knobs a bridge is built with: production uses `Default`, tests shorten the bound.
#[derive(Debug, Clone, Copy)]
pub struct BridgeOptions {
    /// How long a handoff may take: the app coming up, the daemon answering, a window attaching.
    pub app_start_timeout: std::time::Duration,
    /// How long the bridge waits for the GUI to take a queued prompt before removing it and
    /// letting the browser keep the download.
    pub handoff_take_timeout: std::time::Duration,
}

impl Default for BridgeOptions {
    fn default() -> Self {
        Self {
            app_start_timeout: APP_START_TIMEOUT,
            handoff_take_timeout: HANDOFF_TAKE_TIMEOUT,
        }
    }
}

/// Connects to the daemon, starting the app when nothing answers (ADR-0024 decision 2).
///
/// The launch happens at most once per bridge process: a burst of handoff messages on one port
/// must not open a window per message (the spawn storm of BUG-6 round 2, from the other side).
async fn ensure_daemon(
    config: &HostConfig,
    launcher: &dyn AppLauncher,
    app_started: &mut bool,
    deadline: std::time::Instant,
) -> Result<ConnectedClient, HostError> {
    if let Ok(client) = connect_to_daemon(config).await {
        return Ok(client);
    }

    if !*app_started {
        *app_started = true;
        tracing::info!("no daemon answered the handoff; starting the app");
        if !launcher.launch(config) {
            return Err(HostError::Auth("app_unavailable".into()));
        }
    }

    loop {
        match connect_to_daemon(config).await {
            Ok(client) => return Ok(client),
            Err(_) if std::time::Instant::now() >= deadline => {
                tracing::warn!("the app did not answer the handoff in time");
                return Err(HostError::Auth("app_unavailable".into()));
            }
            Err(_) => tokio::time::sleep(APP_START_RETRY_PACE).await,
        }
    }
}

/// Queues a handoff prompt, starting the app when the daemon has no window attached.
///
/// A daemon that answers `no_app` is running with nobody to show a prompt: queueing into it would
/// let the browser cancel its download for a dialog no window will ever draw. The app is started
/// (once per bridge process) and the queue is retried until a window takes it or the bound
/// passes. `Err` carries the reason the extension is told.
async fn enqueue_with_app_start(
    conn: &mut ConnectedClient,
    config: &HostConfig,
    launcher: &dyn AppLauncher,
    app_started: &mut bool,
    deadline: std::time::Instant,
    prompt: &anchor_proto::DownloadPrompt,
) -> Result<String, String> {
    match conn.enqueue_prompt(prompt.clone()).await {
        Ok(prompt_id) => return Ok(prompt_id),
        Err(HostError::NoApp) => {}
        Err(e) => return Err(e.to_string()),
    }

    if !*app_started {
        *app_started = true;
        tracing::info!("no window is attached; starting the app for this handoff");
        if !launcher.launch(config) {
            return Err("app_unavailable".into());
        }
    }

    loop {
        match conn.enqueue_prompt(prompt.clone()).await {
            Ok(prompt_id) => return Ok(prompt_id),
            Err(HostError::NoApp) => {
                if std::time::Instant::now() >= deadline {
                    tracing::warn!(
                        "no window attached in time; the handoff stays with the browser"
                    );
                    return Err("app_unavailable".into());
                }
                tokio::time::sleep(APP_START_RETRY_PACE).await;
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

/// Waits until the GUI has taken a queued prompt and, when `start_immediately` is on, until the
/// provisional job exists. Returns the job id when one exists, otherwise the prompt id (the option
/// is off and the dialog owns the add). A prompt that no window takes is removed and reported as
/// `app_busy`, so the browser keeps the download and the GUI cannot show a later duplicate.
async fn wait_for_handoff(
    conn: &mut ConnectedClient,
    prompt_id: &str,
    url: &str,
    final_url: Option<&str>,
    start_immediately: bool,
    take_timeout: std::time::Duration,
    deadline: std::time::Instant,
) -> Result<String, String> {
    let wait_until = std::cmp::min(deadline, std::time::Instant::now() + take_timeout);
    loop {
        let prompts = conn.list_prompts().await.map_err(|e| e.to_string())?;
        if !prompts.iter().any(|p| p.id == prompt_id) {
            break;
        }
        if std::time::Instant::now() >= wait_until {
            tracing::warn!("the GUI did not take prompt {prompt_id} in time; removing it");
            if let Err(e) = conn.remove_prompt(prompt_id).await {
                tracing::warn!("could not remove prompt {prompt_id}: {e}");
            }
            return Err("app_busy".into());
        }
        tokio::time::sleep(APP_START_RETRY_PACE).await;
    }

    if !start_immediately {
        // With "Start downloading immediately" off, the GUI owns the dialog and sends no request
        // until Start. The prompt being gone is the acceptance (ADR-0116).
        return Ok(prompt_id.to_string());
    }

    let job_until = std::cmp::min(deadline, std::time::Instant::now() + HANDOFF_JOB_GRACE);
    loop {
        if let Ok(jobs) = conn.list_jobs().await {
            if let Some(job) = jobs.iter().find(|j| {
                (j.url == url || j.original_url == url || final_url.is_some_and(|f| j.url == f))
                    && j.state != "Failed"
                    && j.state != "Removed"
            }) {
                tracing::info!(
                    "the add dialog created job {} for prompt {prompt_id}",
                    job.id
                );
                return Ok(job.id.clone());
            }
        }
        if std::time::Instant::now() >= job_until {
            tracing::warn!(
                "the prompt {prompt_id} was taken but no job was visible yet; accepting the \
                 handoff because the GUI owns the dialog"
            );
            return Ok(prompt_id.to_string());
        }
        tokio::time::sleep(APP_START_RETRY_PACE).await;
    }
}

/// Runs the Native Messaging bridge between a Chromium browser process (stdin/stdout)
/// and the primary `anchor-host` daemon.
pub async fn run_nm_bridge<R, W>(reader: R, writer: W, config: &HostConfig) -> Result<(), HostError>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    run_nm_bridge_with(
        reader,
        writer,
        config,
        &SiblingAppLauncher,
        BridgeOptions::default(),
    )
    .await
}

/// `run_nm_bridge` with the app launcher and the handoff bound explicit: the two things tests
/// replace so no test opens a real window (ADR-0024 decision 2).
pub async fn run_nm_bridge_with<R, W>(
    mut reader: R,
    mut writer: W,
    config: &HostConfig,
    launcher: &dyn AppLauncher,
    options: BridgeOptions,
) -> Result<(), HostError>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut client: Option<ConnectedClient> = None;
    let mut handled_any = false;
    // One launch per bridge process: Chrome can hold a port open for a burst of handoffs, and a
    // window per message is worse than a window too few.
    let mut app_started = false;

    loop {
        // Chrome keeps a one-shot host alive until it exits, even after the reply, and a browser
        // can hold stdin open. Once a message has been answered, wait only briefly for another;
        // otherwise each event in a startup burst leaves an idle process behind (BUG-6).
        // Chrome sends one message per `sendNativeMessage` call, so nothing legitimate follows.
        let read = if handled_any {
            match tokio::time::timeout(NM_IDLE_LINGER, anchor_proto::read_nm_message(&mut reader))
                .await
            {
                Ok(read) => read,
                Err(_) => break,
            }
        } else {
            anchor_proto::read_nm_message(&mut reader).await
        };
        let msg: serde_json::Value = match read {
            Ok(m) => {
                handled_any = true;
                m
            }
            Err(ProtoError::Io(ref e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(ProtoError::Json(_)) | Err(ProtoError::Protocol(_)) => {
                handled_any = true;
                let resp = serde_json::json!({
                    "v": 1,
                    "id": "",
                    "type": "rejected",
                    "reason": "malformed_json"
                });
                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                continue;
            }
            Err(e) => {
                tracing::debug!("NM stream error or EOF: {e}");
                break;
            }
        };

        let id = msg
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let msg_type = msg
            .get("type")
            .or_else(|| msg.get("action"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        tracing::info!("NM bridge received message type='{msg_type}', id='{id}'");

        // One bound for the whole handoff: the app coming up, the daemon answering, a window
        // attaching. Past it the browser keeps the download.
        let deadline = std::time::Instant::now() + options.app_start_timeout;

        // Ensure we are connected to the daemon. A handoff with the app closed starts it and waits
        // for its daemon (ADR-0024 decision 2); nothing here ever becomes a headless downloader.
        if client.is_none() {
            match ensure_daemon(config, launcher, &mut app_started, deadline).await {
                Ok(c) => client = Some(c),
                Err(e) => {
                    tracing::warn!("NM bridge failed to connect to daemon: {e}");
                    let resp = serde_json::json!({
                        "v": 1,
                        "id": id,
                        "type": "rejected",
                        "reason": "app_unavailable"
                    });
                    let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                    continue;
                }
            }
        }

        let conn = client.as_mut().unwrap();

        match msg_type {
            "hello" => match conn.hello().await {
                Ok(_) => {
                    tracing::info!("NM bridge hello acknowledged");
                    let resp = serde_json::json!({
                        "v": 1,
                        "id": id,
                        "type": "hello",
                        "host_version": env!("CARGO_PKG_VERSION"),
                        "minimum_extension_api": MIN_EXTENSION_API
                    });
                    let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                }
                Err(e) => {
                    tracing::warn!("NM bridge daemon hello failed: {e}");
                    client = None;
                    let resp = serde_json::json!({
                        "v": 1,
                        "id": id,
                        "type": "rejected",
                        "reason": "app_unavailable"
                    });
                    let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                }
            },
            "add_download" => {
                let url = msg.get("url").and_then(|v| v.as_str()).unwrap_or("");
                if url.is_empty() {
                    tracing::warn!("NM bridge add_download missing url");
                    let resp = serde_json::json!({
                        "v": 1,
                        "id": id,
                        "type": "rejected",
                        "reason": "missing_url"
                    });
                    let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                    continue;
                }

                let lowered = url.to_ascii_lowercase();
                if !(lowered.starts_with("http://") || lowered.starts_with("https://")) {
                    tracing::warn!(
                        "NM bridge rejected add_download with unsupported scheme: url='{}'",
                        redact_url(url)
                    );
                    let resp = serde_json::json!({
                        "v": 1,
                        "id": id,
                        "type": "rejected",
                        "reason": "unsupported_scheme"
                    });
                    let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                    continue;
                }

                let clean_url = redact_url(url);
                // The address this handoff is keyed on (ADR-0145): Chrome's post-redirect target
                // when it gave one, else the address the browser sent, so a shared front door
                // never makes two files look like one download.
                let final_url = msg
                    .get("final_url")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty() && *s != url);
                let address = crate::handlers::handoff_address(url, final_url);
                tracing::info!("NM bridge add_download url='{clean_url}'");

                // "Start downloading immediately" decides whether the GUI creates a provisional
                // job while the dialog is open. The host needs it to know what acceptance means
                // (ADR-0116); a settings read failure falls back to the default (on).
                let start_immediately = conn
                    .get_settings()
                    .await
                    .map(|s| s.start_immediately)
                    .unwrap_or(true);

                // Check for duplicate active job
                let existing_jobs = match conn.list_jobs().await {
                    Ok(jobs) => jobs,
                    Err(_) => {
                        // Retry connect once — starting the app if it is gone, the same way the
                        // first connect does.
                        match ensure_daemon(config, launcher, &mut app_started, deadline).await {
                            Ok(mut new_client) => {
                                let jobs = new_client.list_jobs().await.unwrap_or_default();
                                *conn = new_client;
                                jobs
                            }
                            Err(e) => {
                                tracing::warn!("NM bridge reconnect to daemon failed: {e}");
                                client = None;
                                let resp = serde_json::json!({
                                    "v": 1,
                                    "id": id,
                                    "type": "rejected",
                                    "reason": "app_unavailable"
                                });
                                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                                continue;
                            }
                        }
                    }
                };

                if let Some(dup) = existing_jobs.iter().find(|j| {
                    (j.url == address || j.original_url == address)
                        && (j.state == "Downloading" || j.state == "Probing" || j.state == "Queued")
                }) {
                    tracing::info!(
                        "NM bridge active job duplicate detected for address='{}' (job_id={})",
                        redact_url(address),
                        dup.id
                    );
                    let resp = serde_json::json!({
                        "v": 1,
                        "id": id,
                        "type": "accepted",
                        "job_id": dup.id,
                        "action": "duplicate"
                    });
                    let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                    continue;
                }

                if let Ok(pending_prompts) = conn.list_prompts().await {
                    if let Some(dup) = pending_prompts.iter().find(|p| {
                        crate::handlers::handoff_address(&p.url, p.final_url.as_deref()) == address
                    }) {
                        tracing::info!(
                            "NM bridge duplicate prompt detected for address='{}' (prompt_id={})",
                            redact_url(address),
                            dup.id
                        );
                        match wait_for_handoff(
                            conn,
                            &dup.id,
                            &dup.url,
                            dup.final_url.as_deref(),
                            start_immediately,
                            options.handoff_take_timeout,
                            deadline,
                        )
                        .await
                        {
                            Ok(job_id) => {
                                let resp = serde_json::json!({
                                    "v": 1,
                                    "id": id,
                                    "type": "accepted",
                                    "job_id": job_id,
                                    "handoff_id": dup.id,
                                    "action": "duplicate"
                                });
                                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                            }
                            Err(reason) => {
                                tracing::warn!(
                                    "NM bridge duplicate prompt was not taken: {reason}"
                                );
                                let resp = serde_json::json!({
                                    "v": 1,
                                    "id": id,
                                    "type": "rejected",
                                    "reason": reason
                                });
                                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                            }
                        }
                        continue;
                    }
                }

                let headers = prompt_headers(&msg);
                let target_cookies = msg
                    .get("cookies")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                let prior_cookies = msg
                    .get("prior_cookies")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default();
                // The first request to a handed-off target carries the initial hop's cookies first,
                // with the target host filling only names the initial hop did not have. Internal
                // redirects still strip later; this merge is only the task's hop-0 header.
                let cookies = merge_cookie_headers(prior_cookies, target_cookies);
                let cookies = (!cookies.is_empty()).then_some(cookies);
                let redirected = final_url.is_some();
                tracing::info!(
                    "NM bridge cookie merge: target_bytes={}, prior_bytes={}, merged_bytes={}, redirected={redirected}",
                    target_cookies.trim().len(),
                    prior_cookies.trim().len(),
                    cookies.as_deref().map(str::len).unwrap_or(0)
                );
                let headers_opt = if headers.is_empty() {
                    None
                } else {
                    Some(headers)
                };

                let mut dest_dir: Option<String> = None;
                let filename = msg
                    .get("filename")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        let path = std::path::Path::new(s);
                        if let Some(parent) = path.parent() {
                            if !parent.as_os_str().is_empty() {
                                dest_dir = Some(parent.to_string_lossy().into_owned());
                            }
                        }
                        path.file_name()
                            .map(|f| f.to_string_lossy().into_owned())
                            .unwrap_or_else(|| s.to_string())
                    });

                let prompt = DownloadPrompt {
                    id: format!(
                        "prompt-{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_millis()
                    ),
                    url: url.to_string(),
                    extension_version: msg
                        .get("ext_version")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    extension_ok: extension_api_ok(msg.get("ext_api").and_then(|v| v.as_u64())),
                    file_name: filename,
                    dest_dir,
                    headers: headers_opt,
                    cookies,
                    origin_page: msg
                        .get("origin_page")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    final_url: final_url.map(str::to_string),
                    size: msg.get("size").and_then(|v| v.as_u64()).filter(|n| *n > 0),
                    mime: msg
                        .get("mime")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    segment_urls: msg
                        .get("segment_urls")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty())
                                .collect::<Vec<_>>()
                        })
                        .filter(|v| !v.is_empty()),
                    segment_durations: msg
                        .get("segment_durations")
                        .and_then(|v| v.as_array())
                        .map(|arr| {
                            arr.iter()
                                .filter_map(|v| v.as_f64())
                                .map(|d| if d.is_finite() && d >= 0.0 { d } else { 0.0 })
                                .collect::<Vec<_>>()
                        })
                        .filter(|v| !v.is_empty()),
                    post_data: msg
                        .get("post_data")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    post_content_type: msg
                        .get("post_content_type")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                    prior_post_data: msg
                        .get("prior_post_data")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    prior_post_content_type: msg
                        .get("prior_post_content_type")
                        .and_then(|v| v.as_str())
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty()),
                };

                let has_cookies = prompt.cookies.is_some();
                tracing::info!(
                    "NM bridge enqueuing download prompt for '{clean_url}' (file: {:?}, dest: {:?}, has_cookies={has_cookies})",
                    prompt.file_name,
                    prompt.dest_dir
                );

                match enqueue_with_app_start(
                    conn,
                    config,
                    launcher,
                    &mut app_started,
                    deadline,
                    &prompt,
                )
                .await
                {
                    Ok(prompt_id) => {
                        tracing::info!("NM bridge prompt enqueued successfully: id={prompt_id}");
                        match wait_for_handoff(
                            conn,
                            &prompt_id,
                            &prompt.url,
                            prompt.final_url.as_deref(),
                            start_immediately,
                            options.handoff_take_timeout,
                            deadline,
                        )
                        .await
                        {
                            Ok(job_id) => {
                                let resp = serde_json::json!({
                                    "v": 1,
                                    "id": id,
                                    "type": "accepted",
                                    "job_id": job_id,
                                    "handoff_id": prompt_id,
                                    "action": "new"
                                });
                                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                            }
                            Err(reason) => {
                                tracing::warn!("NM bridge prompt was not taken: {reason}");
                                let resp = serde_json::json!({
                                    "v": 1,
                                    "id": id,
                                    "type": "rejected",
                                    "reason": reason
                                });
                                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                            }
                        }
                    }
                    Err(reason) => {
                        tracing::error!("NM bridge enqueue_prompt failed: {reason}");
                        let resp = serde_json::json!({
                            "v": 1,
                            "id": id,
                            "type": "rejected",
                            "reason": reason
                        });
                        let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
                    }
                }
            }
            unknown => {
                tracing::warn!("NM bridge received unknown message type: {unknown}");
                let resp = serde_json::json!({
                    "v": 1,
                    "id": id,
                    "type": "rejected",
                    "reason": format!("unknown message type: {unknown}")
                });
                let _ = anchor_proto::write_nm_message(&mut writer, &resp).await;
            }
        }
    }

    Ok(())
}

/// Merges the initial hop's cookie header with the target host's, first occurrence wins.
///
/// Cookie header merging is a name-based string merge: the task's initial/parent cookies are the
/// base, and cookies fetched for the target URL are appended only when that name is absent. HTTP
/// `Cookie` has no `Path`/`Domain` attributes, so a name is the whole key.
fn merge_cookie_headers(prior: &str, target: &str) -> String {
    let mut merged = String::new();
    let mut names = std::collections::HashSet::new();
    for part in prior.split(';').chain(target.split(';')) {
        let cookie = part.trim();
        if cookie.is_empty() {
            continue;
        }
        let name = cookie.split('=').next().unwrap_or("").trim();
        if name.is_empty() || !names.insert(name.to_string()) {
            continue;
        }
        if !merged.is_empty() {
            merged.push_str("; ");
        }
        merged.push_str(cookie);
    }
    merged
}

/// Headers the extension captured for the browser's request that produced this download.
///
/// `headers` is the older explicit map. `request_headers` is the observe-only `webRequest`
/// capture and carries the browser's `User-Agent` and `Authorization`, which a signed link can
/// require; keeping them is what replays the browser session. `Cookie` stays in its own field so
/// the engine has one source for it, and hop-by-hop
/// headers the engine owns are never accepted from the wire.
fn prompt_headers(msg: &serde_json::Value) -> std::collections::HashMap<String, String> {
    let mut headers = std::collections::HashMap::new();
    for key in ["headers", "request_headers"] {
        if let Some(map) = msg.get(key).and_then(|v| v.as_object()) {
            for (name, value) in map {
                if drop_prompt_header(name) {
                    continue;
                }
                if let Some(value) = value.as_str() {
                    headers
                        .entry(name.clone())
                        .or_insert_with(|| value.to_string());
                }
            }
        }
    }
    if let Some(referrer) = msg.get("referrer").and_then(|v| v.as_str())
        && !referrer.is_empty()
    {
        headers
            .entry("Referer".to_string())
            .or_insert_with(|| referrer.to_string());
    }
    // Browser handoffs may send the browser User-Agent as a dedicated field instead of a request-header
    // dump. The Firefox path still has it in request_headers, which wins when present.
    if let Some(user_agent) = msg
        .get("user_agent")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        headers
            .entry("User-Agent".to_string())
            .or_insert_with(|| user_agent.to_string());
    }
    headers
}

fn drop_prompt_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("cookie")
        || name.eq_ignore_ascii_case("host")
        || name.eq_ignore_ascii_case("connection")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("range")
        || name.eq_ignore_ascii_case("accept-encoding")
        || name.eq_ignore_ascii_case("keep-alive")
        || name.eq_ignore_ascii_case("te")
        || name.eq_ignore_ascii_case("trailer")
        || name.eq_ignore_ascii_case("transfer-encoding")
        || name.eq_ignore_ascii_case("upgrade")
        || name
            .get(..8)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("proxy-"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::launcher::app_command;
    use super::manifest::{
        BROWSER_TARGETS, FIREFOX_EXTENSION_ID, firefox_manifest, native_messaging_manifest,
    };
    use super::*;

    /// P-28: an app that a handoff starts must be told it was a handoff, so it comes up in the
    /// tray with only the add dialog. The flag is the interface between this crate and the Qt
    /// client, which reads the same string (`MainWindow::startedFromHandoff`, pinned by the Qt
    /// suite's own test); a rename on one side that forgets the other fails here or there.
    #[test]
    fn a_handoff_start_tells_the_app_to_come_up_in_the_tray() {
        let app = Path::new("/opt/anchor/anchor");
        let config = HostConfig {
            ipc_address: HostConfig::default_ipc_address(),
            auth_token: "test-token".into(),
            data_dir: HostConfig::default_data_dir(),
            engine_config: anchor_core::EngineConfig::default(),
        };

        let command = app_command(app, &config, false);

        assert_eq!(command.get_program(), app.as_os_str());
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            ["--from-handoff"],
            "a handoff start asks for the tray, and a default store adds nothing else"
        );
    }

    #[test]
    fn manifest_points_at_the_host_executable() {
        let host = Path::new("/opt/anchor/anchor-host");
        let manifest = native_messaging_manifest(host, "test-extension-id");

        assert_eq!(manifest["name"], "com.anchor.host");
        assert_eq!(manifest["path"], host.to_string_lossy().as_ref());
        assert_eq!(
            manifest["allowed_origins"][0],
            "chrome-extension://test-extension-id/"
        );
    }

    #[test]
    fn firefox_manifest_uses_allowed_extensions_not_origins() {
        let host = Path::new("/opt/anchor/anchor-host");
        let manifest = firefox_manifest(host);

        assert_eq!(manifest["name"], "com.anchor.host");
        assert_eq!(manifest["path"], host.to_string_lossy().as_ref());
        assert_eq!(manifest["allowed_extensions"][0], FIREFOX_EXTENSION_ID);
        assert!(
            manifest.get("allowed_origins").is_none(),
            "Firefox names add-ons by Gecko id, not chrome-extension origins"
        );
    }

    /// P-39: Helium is chromium-branded and found Chrome's registration by fallback, so Chromium's
    /// own location is written too. Edge is registered on Windows. Each family gets its own
    /// location; a shared location would mean one browser quietly overwriting another's manifest.
    #[test]
    fn every_browser_family_has_its_own_native_messaging_location() {
        let mut locations: Vec<&str> = BROWSER_TARGETS
            .iter()
            .map(|(_, location)| *location)
            .collect();
        let expected = if cfg!(windows) { 4 } else { 3 };
        assert_eq!(
            locations.len(),
            expected,
            "Chrome, Edge (Windows), Brave and Chromium's own location"
        );
        locations.sort_unstable();
        let count = locations.len();
        locations.dedup();
        assert_eq!(
            locations.len(),
            count,
            "two browser families share a location"
        );
        assert!(
            locations
                .iter()
                .all(|location| location.ends_with("NativeMessagingHosts")),
            "every location is the directory the manifest is filed under"
        );
    }

    /// The captured browser request is what makes a signed link behave like the browser's own
    /// request. The engine must see its `User-Agent` and `Authorization`; transport headers stay
    /// with the engine, and `Cookie` travels in the prompt's separate field.
    #[test]
    fn captured_browser_headers_reach_the_prompt_without_transport_headers() {
        let msg = serde_json::json!({
            "headers": { "X-Explicit": "one" },
            "request_headers": {
                "User-Agent": "Mozilla/5.0 Chrome/141",
                "Authorization": "Bearer token",
                "Cookie": "SID=secret",
                "Host": "drive.example",
                "Range": "bytes=0-",
                "Accept-Encoding": "gzip"
            },
            "referrer": "https://example.test/page"
        });

        let headers = prompt_headers(&msg);

        assert_eq!(headers["User-Agent"], "Mozilla/5.0 Chrome/141");
        assert_eq!(headers["Authorization"], "Bearer token");
        assert_eq!(headers["X-Explicit"], "one");
        assert_eq!(headers["Referer"], "https://example.test/page");
        for absent in ["Cookie", "Host", "Range", "Accept-Encoding"] {
            assert!(!headers.contains_key(absent), "{absent} must stay out");
        }
    }

    /// Some browser handoff paths send no request-header dump and pass `User-Agent` as its own
    /// field. The host must put it into the prompt headers so the engine does not fall back to its
    /// own UA.
    #[test]
    fn handoff_user_agent_reaches_the_prompt_without_request_headers() {
        let msg = serde_json::json!({
            "headers": {},
            "user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/157.0.0.0",
            "referrer": "https://example.test/page"
        });

        let headers = prompt_headers(&msg);

        assert_eq!(
            headers["User-Agent"],
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/157.0.0.0"
        );
        assert_eq!(headers["Referer"], "https://example.test/page");
    }

    /// The handoff merge is generic and name-based: the initial hop is the base, and a target
    /// cookie with the same name never replaces it.
    #[test]
    fn handoff_cookies_merge_initial_first_and_target_fills_missing() {
        let prior = "SID=from-initial; HSID=initial";
        let target = "OSID=target; SID=from-target; __Secure-OSID=target";

        assert_eq!(
            merge_cookie_headers(prior, target),
            "SID=from-initial; HSID=initial; OSID=target; __Secure-OSID=target"
        );
        assert_eq!(merge_cookie_headers("", target), target);
        assert_eq!(merge_cookie_headers(prior, ""), prior);
        assert_eq!(merge_cookie_headers("", ""), "");
        assert_eq!(
            merge_cookie_headers(" A=1 ; B=2 ", " C=3 ; A=9 "),
            "A=1; B=2; C=3"
        );
    }

    /// The gate is the handoff contract, not the product version: an extension loaded before the
    /// field existed (the first public betas) implements the first contract and must keep working
    /// after an app-only update. Only an explicitly older contract is refused; a newer one is
    /// additive and an older host ignores its extra fields.
    #[test]
    fn the_extension_gate_is_the_handoff_contract() {
        assert!(extension_api_ok(None), "missing means the first contract");
        assert!(extension_api_ok(Some(MIN_EXTENSION_API)));
        assert!(extension_api_ok(Some(MIN_EXTENSION_API + 1)));
        assert!(
            !extension_api_ok(Some(0)),
            "no shipped extension is contract 0"
        );
    }

    #[cfg(windows)]
    #[test]
    fn registration_writes_chromiums_key_so_helium_does_not_need_the_fallback() {
        assert!(
            BROWSER_TARGETS
                .iter()
                .any(|(_, key)| *key == r"Software\Chromium\NativeMessagingHosts"),
            "Helium reads Chromium's key first"
        );
    }
}
