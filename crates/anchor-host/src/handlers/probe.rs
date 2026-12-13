//! The `probe` action: resolve a URL's filename, size and range support without downloading.

use std::collections::HashMap;

use anchor_proto::{ProbeResultDto, Response, ResponseData};

use super::Dispatch;
use crate::redact_url;

pub(crate) async fn probe(
    d: &Dispatch<'_>,
    url: &str,
    headers: &Option<HashMap<String, String>>,
    cookies: &Option<String>,
    post_data: Option<&str>,
    post_content_type: Option<&str>,
) -> Response {
    let Dispatch { id, engine, .. } = *d;
    let clean_url = redact_url(url);
    let has_cookies = cookies
        .as_ref()
        .map(|c| !c.trim().is_empty())
        .unwrap_or(false);
    tracing::info!("IPC Probe: url='{clean_url}', has_cookies={has_cookies}");
    let parsed_url = match url::Url::parse(url) {
        Ok(u) => u,
        Err(e) => {
            return Response::ok(
                id,
                ResponseData::ProbeResult {
                    result: ProbeResultDto {
                        url: url.to_string(),
                        final_url: url.to_string(),
                        file_name: String::new(),
                        total_len: None,
                        ranges_honoured: false,
                        content_type: None,
                        content_disposition: None,
                        etag: None,
                        last_modified: None,
                        error: Some(format!("Invalid URL: {e}")),
                    },
                },
            );
        }
    };

    let mut header_list: Vec<(String, String)> = Vec::new();
    if let Some(h) = headers {
        for (k, v) in h {
            if !k.eq_ignore_ascii_case("cookie") {
                header_list.push((k.clone(), v.clone()));
            }
        }
    }
    if let Some(c) = cookies {
        let trimmed = c.trim();
        if !trimmed.is_empty() {
            header_list.push(("Cookie".to_string(), trimmed.to_string()));
        }
    }

    match engine
        .probe_with_post(
            parsed_url.clone(),
            &header_list,
            post_data,
            post_content_type,
        )
        .await
    {
        Ok(probe) => {
            let is_hls =
                anchor_core::hls::is_hls_source(probe.url.as_str(), probe.content_type.as_deref())
                    || anchor_core::hls::is_hls_source(url, probe.content_type.as_deref());
            let mut file_name = anchor_core::filename::resolve_filename(
                probe.content_disposition.as_deref(),
                &probe.url,
                probe.content_type.as_deref(),
            );
            if is_hls {
                file_name = anchor_core::hls::normalize_hls_filename(&file_name);
            }
            Response::ok(
                id,
                ResponseData::ProbeResult {
                    result: ProbeResultDto {
                        url: url.to_string(),
                        final_url: probe.url.to_string(),
                        file_name,
                        total_len: (!is_hls).then_some(probe.total).flatten(),
                        ranges_honoured: !is_hls && probe.ranges_honoured,
                        content_type: probe.content_type.clone(),
                        content_disposition: probe.content_disposition.clone(),
                        etag: probe.etag.clone(),
                        last_modified: probe.last_modified.clone(),
                        error: None,
                    },
                },
            )
        }
        Err(err) => {
            let mut fallback_name =
                anchor_core::filename::resolve_filename(None, &parsed_url, None);
            if anchor_core::hls::is_hls_source(url, None) {
                fallback_name = anchor_core::hls::normalize_hls_filename(&fallback_name);
            }
            Response::ok(
                id,
                ResponseData::ProbeResult {
                    result: ProbeResultDto {
                        url: url.to_string(),
                        final_url: url.to_string(),
                        file_name: fallback_name,
                        total_len: None,
                        ranges_honoured: false,
                        content_type: None,
                        content_disposition: None,
                        etag: None,
                        last_modified: None,
                        error: Some(err.to_string()),
                    },
                },
            )
        }
    }
}
