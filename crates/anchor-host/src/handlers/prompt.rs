//! Prompt actions: the browser capture queue (enqueue, pop, list, remove) the GUI drains.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use anchor_proto::{DownloadPrompt, Response, ResponseData};

use super::Dispatch;
use crate::redact_url;

/// The address a handoff is keyed on: Chrome's post-redirect target when the handoff carried one,
/// else the address the browser sent (ADR-0145). A shared front door a handoff has already
/// resolved past never makes two different files look like one download.
pub(crate) fn handoff_address<'a>(url: &'a str, final_url: Option<&'a str>) -> &'a str {
    match final_url {
        Some(final_url) if !final_url.is_empty() && final_url != url => final_url,
        _ => url,
    }
}

/// The browser-capture queue plus the count of prompts ever added (P-23).
///
/// The change feed announces by that count, not by the queue length: a pop and an add between two
/// samples leave the length unchanged, and the handoff behind them would wait for an unrelated
/// change. One lock guards both, so a sample cannot see one without the other.
#[derive(Default)]
pub(crate) struct PromptQueue {
    queue: VecDeque<DownloadPrompt>,
    enqueued: u64,
}

impl PromptQueue {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }

    /// How many prompts have been added over the host's life; only ever grows.
    pub(crate) fn enqueued(&self) -> u64 {
        self.enqueued
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &DownloadPrompt> {
        self.queue.iter()
    }

    pub(crate) fn push(&mut self, prompt: DownloadPrompt) {
        self.queue.push_back(prompt);
        self.enqueued += 1;
    }

    pub(crate) fn pop(&mut self) -> Option<DownloadPrompt> {
        self.queue.pop_front()
    }

    /// Drops one queued prompt by id. Returns true when it was still waiting; false when the GUI
    /// already popped it or another handoff removed it.
    pub(crate) fn remove(&mut self, prompt_id: &str) -> bool {
        let Some(index) = self.queue.iter().position(|p| p.id == prompt_id) else {
            return false;
        };
        self.queue.remove(index);
        true
    }
}

pub(crate) async fn enqueue_prompt(d: &Dispatch<'_>, prompt: &DownloadPrompt) -> Response {
    let Dispatch {
        id,
        prompts,
        gui_connected,
        ..
    } = *d;
    let clean_url = redact_url(&prompt.url);
    // The resolved address is the key (ADR-0145); the front door the handoff came through is not.
    let address = handoff_address(&prompt.url, prompt.final_url.as_deref());
    let clean_address = redact_url(address);
    let has_cookies = prompt
        .cookies
        .as_ref()
        .map(|c| !c.trim().is_empty())
        .unwrap_or(false);
    tracing::info!(
        "IPC EnqueuePrompt: id={}, url='{clean_address}', file_name={:?}, dest_dir={:?}, has_cookies={has_cookies}",
        prompt.id,
        prompt.file_name,
        prompt.dest_dir
    );

    // A window must be attached before anything is queued. The answer `no_app` tells the
    // native-messaging bridge to start the app (ADR-0024 decision 2; the host itself never opens
    // a window, decision 3); queueing into a daemon no window is attached to would let the
    // browser cancel its download for a prompt nothing can show.
    if !gui_connected.load(Ordering::SeqCst) {
        tracing::info!("IPC EnqueuePrompt refused: no window is attached (url='{clean_url}')");
        return Response::error(id, "no_app");
    }

    let mut q = prompts.lock().await;
    if let Some(dup) = q
        .iter()
        .find(|p| handoff_address(&p.url, p.final_url.as_deref()) == address)
    {
        tracing::info!(
            "Duplicate prompt detected for address='{clean_address}': prompt_id={}",
            dup.id
        );
        Response::ok(
            id,
            ResponseData::JobAdded {
                job_id: dup.id.clone(),
                job: None,
            },
        )
    } else {
        let prompt_id = prompt.id.clone();
        q.push(prompt.clone());
        Response::ok(
            id,
            ResponseData::JobAdded {
                job_id: prompt_id,
                job: None,
            },
        )
    }
}

pub(crate) async fn pop_prompt(d: &Dispatch<'_>) -> Response {
    let Dispatch { id, prompts, .. } = *d;
    let mut q = prompts.lock().await;
    let p = q.pop();
    if let Some(ref prompt) = p {
        let clean_url = redact_url(&prompt.url);
        tracing::info!(
            "IPC PopPrompt: dispatched prompt {} for url='{clean_url}'",
            prompt.id
        );
    }
    Response::ok(
        id,
        ResponseData::Prompt {
            prompt: p.map(Box::new),
        },
    )
}

pub(crate) async fn list_prompts(d: &Dispatch<'_>) -> Response {
    let Dispatch { id, prompts, .. } = *d;
    let q = prompts.lock().await;
    let list: Vec<DownloadPrompt> = q.iter().cloned().collect();
    Response::ok(id, ResponseData::PromptList { prompts: list })
}

/// Drops a queued prompt that no window took. The native-messaging bridge calls this when its
/// handoff wait expires, so the browser can keep the download without a later duplicate dialog
/// appearing for the same URL.
pub(crate) async fn remove_prompt(d: &Dispatch<'_>, prompt_id: &str) -> Response {
    let Dispatch { id, prompts, .. } = *d;
    let mut q = prompts.lock().await;
    if q.remove(prompt_id) {
        tracing::info!("IPC RemovePrompt: removed prompt {prompt_id}");
    } else {
        tracing::info!("IPC RemovePrompt: prompt {prompt_id} was already taken or removed");
    }
    Response::ok(id, ResponseData::Empty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_handoff_is_keyed_on_the_address_it_resolved_to() {
        // Chrome reported a redirect: the resolved target is the key, so a shared front door does
        // not make two different files the same download (ADR-0145).
        assert_eq!(
            handoff_address(
                "https://front.example/download",
                Some("https://cdn.example/f/one")
            ),
            "https://cdn.example/f/one"
        );
        // No redirect: the address the browser sent is the key.
        assert_eq!(
            handoff_address("https://front.example/download", None),
            "https://front.example/download"
        );
        // An empty or identical final URL carries no redirect information.
        assert_eq!(
            handoff_address("https://front.example/download", Some("")),
            "https://front.example/download"
        );
        assert_eq!(
            handoff_address(
                "https://front.example/download",
                Some("https://front.example/download")
            ),
            "https://front.example/download"
        );
    }

    fn prompt(id: &str) -> DownloadPrompt {
        DownloadPrompt {
            id: id.to_string(),
            url: format!("https://example.test/{id}"),
            file_name: Some(format!("{id}.zip")),
            dest_dir: None,
            headers: None,
            cookies: None,
            origin_page: None,
            final_url: None,
            size: None,
            mime: None,
            segment_urls: None,
            segment_durations: None,
            post_data: None,
            post_content_type: None,
            prior_post_data: None,
            prior_post_content_type: None,
            extension_version: None,
            extension_ok: true,
        }
    }

    #[test]
    fn remove_drops_only_the_named_prompt() {
        let mut queue = PromptQueue::new();
        queue.push(prompt("first"));
        queue.push(prompt("second"));

        assert!(queue.remove("first"));
        assert_eq!(queue.len(), 1);
        assert_eq!(queue.iter().next().map(|p| p.id.as_str()), Some("second"));

        assert!(!queue.remove("first"));
        assert!(!queue.remove("missing"));
        assert_eq!(queue.len(), 1);
    }
}
