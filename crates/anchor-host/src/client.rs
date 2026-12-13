//! Rust IPC client (`HostClient` and `ConnectedClient`) used by the CLI, Native Messaging bridge,
//! and integration tests.

use anchor_proto::{
    Action, Event, JobSummaryDto, ProbeResultDto, ProtoError, Request, Response, ResponseData,
    ResponseResult, SettingsDto, decode_message, encode_message,
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::HostError;
#[cfg(windows)]
use crate::server::open_pipe_client;

/// One line of the server's stream on a subscribed connection: an answer to a request, or a
/// pushed change frame (`subscribe`, docs/protocol.md 2.15). Frames carry no id and can arrive
/// between any two replies.
// The size difference is the protocol's own shape — `Response` carries the largest action's
// fields — and these frames are counted per request, not queued in the thousands.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ServerMessage {
    Response(Response),
    Event(Event),
}

pub struct HostClient {
    ipc_address: String,
    auth_token: String,
}

impl HostClient {
    pub fn new(ipc_address: impl Into<String>, auth_token: impl Into<String>) -> Self {
        Self {
            ipc_address: ipc_address.into(),
            auth_token: auth_token.into(),
        }
    }

    pub async fn connect(&self) -> Result<ConnectedClient, HostError> {
        ConnectedClient::connect(&self.ipc_address, &self.auth_token).await
    }
}

pub struct ConnectedClient {
    #[cfg(windows)]
    reader: tokio::io::Lines<
        BufReader<tokio::io::ReadHalf<tokio::net::windows::named_pipe::NamedPipeClient>>,
    >,
    #[cfg(windows)]
    writer: tokio::io::WriteHalf<tokio::net::windows::named_pipe::NamedPipeClient>,

    #[cfg(unix)]
    reader: tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    #[cfg(unix)]
    writer: tokio::net::unix::OwnedWriteHalf,

    token: String,
    req_counter: u64,
}

impl ConnectedClient {
    pub async fn connect(ipc_address: &str, token: &str) -> Result<Self, HostError> {
        #[cfg(windows)]
        {
            let client = open_pipe_client(ipc_address).await?;
            let (r, writer) = tokio::io::split(client);
            let reader = BufReader::new(r).lines();
            Ok(Self {
                reader,
                writer,
                token: token.to_string(),
                req_counter: 0,
            })
        }
        #[cfg(unix)]
        {
            use tokio::net::UnixStream;
            let stream = UnixStream::connect(ipc_address).await?;
            let (r, writer) = stream.into_split();
            let reader = BufReader::new(r).lines();
            Ok(Self {
                reader,
                writer,
                token: token.to_string(),
                req_counter: 0,
            })
        }
    }

    async fn transact(&mut self, req: &Request) -> Result<Response, HostError> {
        let encoded = encode_message(req)?;
        self.writer.write_all(encoded.as_bytes()).await?;
        self.writer.flush().await?;
        self.next_response().await
    }

    pub async fn send_request(&mut self, action: Action) -> Result<Response, HostError> {
        self.req_counter += 1;
        let id = format!("req-{}", self.req_counter);
        let req = Request::new(id, action);
        self.transact(&req).await
    }

    /// Sends a request and returns its id **without waiting for the answer**. Two of these on one
    /// connection are what a concurrency test needs (see `next_response`); the ordinary path is
    /// `send_request`, which sends and waits.
    pub async fn send_without_waiting(&mut self, action: Action) -> Result<String, HostError> {
        self.req_counter += 1;
        let id = format!("req-{}", self.req_counter);
        let req = Request::new(id, action);
        let encoded = encode_message(&req)?;
        self.writer.write_all(encoded.as_bytes()).await?;
        self.writer.flush().await?;
        Ok(req.id)
    }

    /// The next answer on this connection. Pushed frames (`ServerMessage::Event`) are skipped:
    /// they answer nothing. Use [`ConnectedClient::next_message`] to see them.
    ///
    /// Requests on one connection are served concurrently, so with more than one in flight the
    /// answers may arrive in any order.
    pub async fn next_response(&mut self) -> Result<Response, HostError> {
        loop {
            match self.next_message().await? {
                ServerMessage::Response(response) => return Ok(response),
                ServerMessage::Event(_) => {}
            }
        }
    }

    /// The next line as it arrived: an answer or a pushed change frame.
    pub async fn next_message(&mut self) -> Result<ServerMessage, HostError> {
        let line = self.reader.next_line().await?.ok_or_else(|| {
            HostError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "server closed connection",
            ))
        })?;
        let value: serde_json::Value = decode_message(&line)?;
        if value.get("event").is_some() {
            Ok(ServerMessage::Event(serde_json::from_value(value)?))
        } else {
            Ok(ServerMessage::Response(serde_json::from_value(value)?))
        }
    }

    pub async fn hello(&mut self) -> Result<ResponseData, HostError> {
        self.hello_with_client_id("0.1.0").await
    }

    pub async fn hello_with_client_id(
        &mut self,
        client_version: &str,
    ) -> Result<ResponseData, HostError> {
        let resp = self
            .send_request(Action::Hello {
                token: self.token.clone(),
                client_version: client_version.into(),
            })
            .await?;
        match resp.result {
            ResponseResult::Ok { data } => Ok(data),
            ResponseResult::Error { error } => Err(HostError::Auth(error)),
        }
    }

    pub async fn add_job(&mut self, url: &str) -> Result<String, HostError> {
        self.add_job_with_options(url, None).await
    }

    pub async fn add_job_with_options(
        &mut self,
        url: &str,
        dest_dir: Option<String>,
    ) -> Result<String, HostError> {
        self.add_job_ext(url, dest_dir, None, false).await
    }

    pub async fn add_job_ext(
        &mut self,
        url: &str,
        dest_dir: Option<String>,
        file_name: Option<String>,
        paused: bool,
    ) -> Result<String, HostError> {
        let resp = self
            .send_request(Action::AddJob {
                url: url.into(),
                dest_dir,
                file_name,
                priority: None,
                headers: None,
                cookies: None,
                origin_page: None,
                checksum: None,
                paused: Some(paused),
                exists_policy: None,
                facts: None,
                dialog_cap: None,
                segment_urls: None,
                segment_durations: None,
                post_data: None,
                post_content_type: None,
                prior_post_data: None,
                prior_post_content_type: None,
            })
            .await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::JobAdded { job_id, .. },
            } => Ok(job_id),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn add_job_full(
        &mut self,
        url: &str,
        dest_dir: Option<String>,
        file_name: Option<String>,
        headers: Option<std::collections::HashMap<String, String>>,
        cookies: Option<String>,
        paused: Option<bool>,
    ) -> Result<String, HostError> {
        self.add_job_with_policy(url, dest_dir, file_name, headers, cookies, paused, None)
            .await
    }

    /// `add_job_full` plus the file-exists policy (ADR-0018): `"resume"`, `"rename"`,
    /// `"overwrite"`, or `None` for the historical no-clobber bump.
    #[allow(clippy::too_many_arguments)]
    pub async fn add_job_with_policy(
        &mut self,
        url: &str,
        dest_dir: Option<String>,
        file_name: Option<String>,
        headers: Option<std::collections::HashMap<String, String>>,
        cookies: Option<String>,
        paused: Option<bool>,
        exists_policy: Option<String>,
    ) -> Result<String, HostError> {
        let resp = self
            .send_request(Action::AddJob {
                url: url.into(),
                dest_dir,
                file_name,
                priority: None,
                headers,
                cookies,
                origin_page: None,
                checksum: None,
                paused,
                exists_policy,
                facts: None,
                dialog_cap: None,
                segment_urls: None,
                segment_durations: None,
                post_data: None,
                post_content_type: None,
                prior_post_data: None,
                prior_post_content_type: None,
            })
            .await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::JobAdded { job_id, .. },
            } => Ok(job_id),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn enqueue_prompt(
        &mut self,
        prompt: anchor_proto::DownloadPrompt,
    ) -> Result<String, HostError> {
        let resp = self.send_request(Action::EnqueuePrompt { prompt }).await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::JobAdded { job_id, .. },
            } => Ok(job_id),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            // The daemon has no window attached: the browser handoff must start the app and try
            // again rather than accept a prompt nothing can show (ADR-0024).
            ResponseResult::Error { error } if error == "no_app" => Err(HostError::NoApp),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn pop_prompt(&mut self) -> Result<Option<anchor_proto::DownloadPrompt>, HostError> {
        let resp = self.send_request(Action::PopPrompt).await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::Prompt { prompt },
            } => Ok(prompt.map(|p| *p)),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    /// Drops a queued prompt that no window took. The bridge uses it when its handoff wait
    /// expires, so a duplicate dialog cannot appear after the browser already kept the download.
    pub async fn remove_prompt(&mut self, prompt_id: &str) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::RemovePrompt {
                prompt_id: prompt_id.to_string(),
            })
            .await?;
        Self::expect_ok(resp)
    }

    /// Asks this connection to receive change frames (docs/protocol.md 2.15). After this, read
    /// with [`ConnectedClient::next_message`] to see them; `next_response` skips them.
    pub async fn subscribe(&mut self) -> Result<(), HostError> {
        let resp = self.send_request(Action::Subscribe).await?;
        Self::expect_ok(resp)
    }

    pub async fn probe(
        &mut self,
        url: &str,
        headers: Option<std::collections::HashMap<String, String>>,
        cookies: Option<String>,
    ) -> Result<ProbeResultDto, HostError> {
        let resp = self
            .send_request(Action::Probe {
                url: url.into(),
                headers,
                cookies,
                post_data: None,
                post_content_type: None,
            })
            .await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::ProbeResult { result },
            } => Ok(result),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    /// Read-only target check for the file-exists prompt and the disk preflight (ADR-0018):
    /// existence, size, the first free `(n)` name, the resumable job that owns the target, and the
    /// destination volume's free space. It creates, deletes and touches nothing.
    pub async fn check_target(
        &mut self,
        dest_dir: Option<String>,
        file_name: &str,
    ) -> Result<anchor_proto::TargetCheckDto, HostError> {
        self.check_target_for(dest_dir, file_name, None).await
    }

    /// The same check for a dialog's own job (ADR-0097): the answer then carries how much of
    /// that job's declared length is still to be written into `dest_dir`.
    pub async fn check_target_for(
        &mut self,
        dest_dir: Option<String>,
        file_name: &str,
        job_id: Option<String>,
    ) -> Result<anchor_proto::TargetCheckDto, HostError> {
        let resp = self
            .send_request(Action::CheckTarget {
                dest_dir,
                file_name: file_name.to_string(),
                job_id,
            })
            .await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::TargetCheck { result },
            } => Ok(result),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn list_prompts(&mut self) -> Result<Vec<anchor_proto::DownloadPrompt>, HostError> {
        let resp = self.send_request(Action::ListPrompts).await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::PromptList { prompts },
            } => Ok(prompts),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn get_settings(&mut self) -> Result<SettingsDto, HostError> {
        let resp = self.send_request(Action::GetSettings).await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::Settings { settings },
            } => Ok(settings),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn set_settings(&mut self, settings: SettingsDto) -> Result<SettingsDto, HostError> {
        let resp = self.send_request(Action::SetSettings { settings }).await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::Settings { settings },
            } => Ok(settings),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    pub async fn pause_job(&mut self, job_id: &str) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::PauseJob {
                job_id: job_id.into(),
            })
            .await?;
        Self::expect_ok(resp)
    }

    pub async fn resume_job(&mut self, job_id: &str) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::ResumeJob {
                job_id: job_id.into(),
            })
            .await?;
        Self::expect_ok(resp)
    }

    /// Answers a from-zero restart prompt: true restarts at byte 0, false leaves the job paused.
    pub async fn restart_job(&mut self, job_id: &str, restart: bool) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::RestartJob {
                job_id: job_id.into(),
                restart,
            })
            .await?;
        Self::expect_ok(resp)
    }

    pub async fn cancel_job(&mut self, job_id: &str) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::CancelJob {
                job_id: job_id.into(),
            })
            .await?;
        Self::expect_ok(resp)
    }

    /// Sets one download's runtime speed limit in bytes per second; 0 clears it (ADR-0015).
    pub async fn set_job_speed_limit(
        &mut self,
        job_id: &str,
        bytes_per_sec: u64,
    ) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::SetJobSpeedLimit {
                job_id: job_id.into(),
                bytes_per_sec,
            })
            .await?;
        Self::expect_ok(resp)
    }

    pub async fn remove_job(&mut self, job_id: &str, delete_file: bool) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::RemoveJob {
                job_id: job_id.into(),
                delete_file,
            })
            .await?;
        Self::expect_ok(resp)
    }

    pub async fn refresh_job(&mut self, job_id: &str, new_url: &str) -> Result<(), HostError> {
        let resp = self
            .send_request(Action::RefreshJob {
                job_id: job_id.into(),
                new_url: new_url.into(),
                headers: None,
                cookies: None,
            })
            .await?;
        Self::expect_ok(resp)
    }

    pub async fn list_jobs(&mut self) -> Result<Vec<JobSummaryDto>, HostError> {
        let resp = self.send_request(Action::ListJobs).await?;
        match resp.result {
            ResponseResult::Ok {
                data: ResponseData::JobList { jobs },
            } => Ok(jobs),
            ResponseResult::Ok { .. } => Err(HostError::Proto(ProtoError::Protocol(
                "unexpected response data".into(),
            ))),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }

    fn expect_ok(resp: Response) -> Result<(), HostError> {
        match resp.result {
            ResponseResult::Ok { .. } => Ok(()),
            ResponseResult::Error { error } => Err(HostError::Proto(ProtoError::Protocol(error))),
        }
    }
}
