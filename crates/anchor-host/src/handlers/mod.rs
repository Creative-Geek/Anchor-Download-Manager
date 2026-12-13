//! IPC request dispatch: the single `match` over `Action`, split by action family.
//!
//! Each arm hands its body to the module that owns it (`jobs`, `prompt`, `settings`,
//! `probe`), so step 7 and step 9 add a line to this table instead of editing a 420-line
//! function. `docs/protocol.md` is the contract and the `host_ipc` tests are the proof:
//! this split moved code, it did not change a wire shape.

mod jobs;
mod probe;
mod prompt;
mod settings;
mod target;

/// Re-exported for the change feed: one job snapshot becomes one DTO the same way `list_jobs`
/// does it, so a frame and a reply can never describe the same job differently.
pub(crate) use jobs::dto_from_snapshot;
/// The prompt queue carries its own enqueue count, which is what the change feed announces by
/// (P-23); `lib` and `feed` name the type, so it is re-exported here.
pub(crate) use prompt::PromptQueue;
/// The address a handoff is keyed on (ADR-0145), shared by the prompt queue and the native-
/// messaging bridge so both answer "same download?" the same way.
pub(crate) use prompt::handoff_address;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anchor_core::Engine;
use anchor_proto::{Action, Request, Response, ResponseData};

/// The Qt client is the one GUI that receives browser prompts. The string is an exact
/// identifier — never append a version number. (The retired egui client's `anchor-app` marker
/// is no longer recognized: that app was removed from the tree on 2026-10-20 and nothing sends
/// it anymore.)
fn is_gui_client(client_version: &str) -> bool {
    client_version == "anchor-qt"
}

/// The answer to a `hello`, plus what the connection learns from it.
pub(crate) struct Handshake {
    pub(crate) response: Response,
    pub(crate) authenticated: bool,
    pub(crate) is_gui: bool,
}

/// The `hello` handshake: the one request that changes the connection's own state, so it runs in
/// the connection's read loop rather than in a spawned task.
pub(crate) fn handshake(
    id: &str,
    token: &str,
    client_version: &str,
    expected_token: &str,
    gui_connected: &AtomicBool,
    start_time: Instant,
) -> Handshake {
    if token == expected_token {
        let is_gui = is_gui_client(client_version);
        if is_gui {
            gui_connected.store(true, Ordering::SeqCst);
            tracing::info!("GUI client registered and connected");
        }
        tracing::info!(
            "IPC client authenticated successfully (client_version: '{client_version}')"
        );
        Handshake {
            response: Response::ok(
                id,
                ResponseData::Hello {
                    host_version: env!("CARGO_PKG_VERSION").into(),
                    uptime_secs: start_time.elapsed().as_secs(),
                },
            ),
            authenticated: true,
            is_gui,
        }
    } else {
        tracing::warn!("IPC client auth rejected: invalid auth token");
        Handshake {
            response: Response::error(id, "Unauthorized: invalid auth token"),
            authenticated: false,
            is_gui: false,
        }
    }
}

/// Everything a handler needs besides the fields of its own action: the request id it must echo,
/// the engine, the browser-prompt queue, and whether a window (a GUI client) is attached — the
/// prompt path refuses a handoff while none is (ADR-0024).
pub(crate) struct Dispatch<'a> {
    pub(crate) id: &'a str,
    pub(crate) engine: &'a Engine,
    pub(crate) prompts: &'a tokio::sync::Mutex<PromptQueue>,
    pub(crate) gui_connected: &'a AtomicBool,
}

/// Dispatch one authenticated request. The caller owns the connection's state (`hello` and the
/// auth gate run in the read loop, `handlers::handshake`), which is what lets this run in a task
/// of its own: requests on one connection are served concurrently, so a slow `probe` cannot
/// starve `list_jobs`, `set_settings` or `check_target` behind it.
pub(crate) async fn process_request(
    req: &Request,
    engine: &Engine,
    prompts: &tokio::sync::Mutex<PromptQueue>,
    gui_connected: &AtomicBool,
) -> Response {
    let d = Dispatch {
        id: &req.id,
        engine,
        prompts,
        gui_connected,
    };
    match &req.action {
        Action::AddJob {
            url,
            dest_dir,
            file_name,
            priority: _,
            headers,
            cookies,
            origin_page,
            checksum,
            paused,
            exists_policy,
            facts,
            dialog_cap,
            segment_urls,
            segment_durations,
            post_data,
            post_content_type,
            prior_post_data,
            prior_post_content_type,
        } => {
            jobs::add_job(
                &d,
                jobs::NewJob {
                    url,
                    dest_dir,
                    file_name,
                    headers,
                    cookies,
                    origin_page,
                    checksum,
                    paused,
                    exists_policy,
                    facts: facts.as_deref(),
                    dialog_cap: *dialog_cap,
                    segment_urls: segment_urls.as_deref(),
                    segment_durations: segment_durations.as_deref(),
                    post_data: post_data.as_deref(),
                    post_content_type: post_content_type.as_deref(),
                    prior_post_data: prior_post_data.as_deref(),
                    prior_post_content_type: prior_post_content_type.as_deref(),
                },
            )
            .await
        }
        Action::PauseJob { job_id } => jobs::pause_job(&d, job_id).await,
        Action::AdoptJob {
            job_id,
            dest_dir,
            file_name,
            checksum,
            paused,
        } => jobs::adopt_job(&d, job_id, dest_dir, file_name, checksum, *paused).await,
        Action::ResumeJob { job_id } => jobs::resume_job(&d, job_id).await,
        Action::RestartJob { job_id, restart } => jobs::restart_job(&d, job_id, *restart).await,
        Action::CancelJob { job_id } => jobs::cancel_job(&d, job_id).await,
        Action::SetJobSpeedLimit {
            job_id,
            bytes_per_sec,
        } => jobs::set_job_speed_limit(&d, job_id, bytes_per_sec).await,
        Action::RemoveJob {
            job_id,
            delete_file,
        } => jobs::remove_job(&d, job_id, delete_file).await,
        Action::RefreshJob {
            job_id,
            new_url,
            headers,
            cookies,
        } => jobs::refresh_job(&d, job_id, new_url, headers, cookies).await,
        Action::PauseAll => jobs::pause_all(&d).await,
        Action::ResumeAll => jobs::resume_all(&d).await,
        Action::ListJobs => jobs::list_jobs(&d).await,
        Action::GetJob { job_id } => jobs::get_job(&d, job_id).await,
        Action::EnqueuePrompt { prompt } => prompt::enqueue_prompt(&d, prompt).await,
        Action::PopPrompt => prompt::pop_prompt(&d).await,
        Action::ListPrompts => prompt::list_prompts(&d).await,
        Action::RemovePrompt { prompt_id } => prompt::remove_prompt(&d, prompt_id).await,
        Action::GetSettings => settings::get_settings(&d).await,
        Action::SetSettings { settings } => settings::set_settings(&d, settings).await,
        Action::Probe {
            url,
            headers,
            cookies,
            post_data,
            post_content_type,
        } => {
            probe::probe(
                &d,
                url,
                headers,
                cookies,
                post_data.as_deref(),
                post_content_type.as_deref(),
            )
            .await
        }
        Action::CheckTarget {
            dest_dir,
            file_name,
            job_id,
        } => target::check_target(&d, dest_dir, file_name, job_id).await,
        // The reply is this arm's whole job: the connection loop stops the daemon once the
        // answer is on the wire, so a client always sees what its request did (ADR-0023).
        Action::Shutdown => Response::ok(&req.id, ResponseData::Empty),
        // Not reachable: the read loop intercepts `subscribe`, because joining the change feed
        // needs the connection's own reply channel. Answering rather than panicking keeps that a
        // property of the design.
        Action::Subscribe => {
            tracing::error!("subscribe reached the dispatcher; the read loop owns the feed");
            Response::error(&req.id, "subscribe is handled by the connection")
        }
        // Not reachable: the read loop intercepts `hello`, because it owns the connection's own
        // state. Answering rather than panicking keeps that a property of the design and not a
        // way for a client to take the daemon down.
        Action::Hello { .. } => {
            tracing::error!("hello reached the dispatcher; the read loop owns the handshake");
            Response::error(&req.id, "Unauthorized: must handshake with hello first")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_gui_client;

    #[test]
    fn the_gui_marker_is_recognised_exactly() {
        assert!(is_gui_client("anchor-qt"));
        assert!(
            !is_gui_client("anchor-app"),
            "the retired egui client is gone; its marker is not a GUI anymore"
        );
        assert!(
            !is_gui_client("anchor-qt/0.1.0"),
            "a version suffix breaks the exact match the host uses"
        );
        assert!(!is_gui_client("anchor-cli"));
        assert!(!is_gui_client(""));
    }
}
