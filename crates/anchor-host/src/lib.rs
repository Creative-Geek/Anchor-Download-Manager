//! Anchor Host service & IPC server.
//!
//! Provides the long-running host process that owns `anchor_core::Engine`
//! and exposes IPC communication over named pipes (Windows) and Unix domain sockets (macOS/Linux).

mod client;
mod feed;
mod handlers;
mod native_messaging;
mod server;

pub use client::{ConnectedClient, HostClient, ServerMessage};
pub use native_messaging::{
    APP_START_TIMEOUT, AppLauncher, BridgeOptions, FIREFOX_EXTENSION_ID, PINNED_EXTENSION_ID,
    RegistrationReport, RegistrationTarget, register_native_messaging_manifest, run_nm_bridge,
    run_nm_bridge_with,
};

use std::path::PathBuf;
use std::time::Instant;

use anchor_core::{DownloadError, Engine, EngineConfig};
use anchor_proto::ProtoError;
use tokio::sync::watch;

use self::server::run_server;

/// The path of a sibling executable in the same directory as `current`, with the platform
/// suffix added. `stem` is the binary name without the suffix (`anchor`, `anchor-host`).
pub(crate) fn sibling_executable(current: &std::path::Path, stem: &str) -> PathBuf {
    let name = if cfg!(windows) {
        format!("{stem}.exe")
    } else {
        stem.to_string()
    };
    current.with_file_name(name)
}

/// The desktop app a browser handoff starts, when it exists next to this executable.
///
/// Never the host itself: a host launched as if it were the app would give Chrome a second host
/// in stdio mode and no window at all (ADR-0024 decision 2 — the app is what a handoff opens).
pub(crate) fn app_executable_for(current: &std::path::Path) -> Option<PathBuf> {
    let candidate = sibling_executable(current, "anchor");
    if candidate == current {
        return None;
    }
    candidate.is_file().then_some(candidate)
}

/// The Native Messaging host executable: the sibling `anchor-host` when present, otherwise the
/// current process only when it *is* the host. A GUI must never register itself; that mistake
/// makes Chrome launch the GUI in stdio mode.
pub(crate) fn native_host_executable(current: &std::path::Path) -> Result<PathBuf, HostError> {
    let candidate = sibling_executable(current, "anchor-host");
    if candidate.is_file() {
        return Ok(candidate);
    }
    if current.file_stem().and_then(|name| name.to_str()) == Some("anchor-host") {
        return Ok(current.to_path_buf());
    }
    Err(HostError::Io(std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "anchor-host executable not found next to the caller",
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anchor_proto::{Action, ResponseData, ResponseResult};

    /// The handoff's start target is the sibling app — and never this executable. A host
    /// launched as its own "app" would come up in stdio mode with no window (ADR-0024).
    #[test]
    fn the_app_to_start_is_the_sibling_app_and_never_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let host = dir.path().join(sibling_executable(
            std::path::Path::new("anchor-host"),
            "anchor-host",
        ));
        let app = dir
            .path()
            .join(sibling_executable(std::path::Path::new("anchor"), "anchor"));

        assert_eq!(
            app_executable_for(&host),
            None,
            "a missing sibling app is no start target"
        );

        std::fs::write(&app, b"stub").unwrap();
        assert_eq!(
            app_executable_for(&host),
            Some(app.clone()),
            "the sibling app is the start target"
        );
        assert_eq!(
            app_executable_for(&app),
            None,
            "the app must never be mistaken for something to start as itself"
        );
    }

    /// A host that cannot bind its pipe must fail instead of reporting itself as listening. It
    /// used to stay alive holding no pipe, so a client saw "no host" and started another one on
    /// every retry (the spawn storm).
    #[cfg(windows)]
    #[test]
    fn start_reports_a_pipe_it_cannot_bind() {
        use tokio::net::windows::named_pipe::ServerOptions;

        let dir = tempfile::tempdir().unwrap();
        let address = r"\\.\pipe\anchor-test-already-bound".to_string();

        let runtime = tokio::runtime::Runtime::new().unwrap();

        // Hold the name the way a running host holds it, so the next first-instance bind fails.
        // `create` registers with the runtime, so it runs inside it.
        let _held = runtime.block_on(async {
            ServerOptions::new()
                .first_pipe_instance(true)
                .create(&address)
                .unwrap()
        });

        let config = HostConfig {
            ipc_address: address,
            auth_token: "test-token".into(),
            data_dir: dir.path().to_path_buf(),
            engine_config: EngineConfig::default(),
        };

        let started = runtime.block_on(Host::new(config).start());

        assert!(
            started.is_err(),
            "a host that cannot bind its pipe must not report itself as listening"
        );
    }

    /// A window's Exit asks the daemon to stop (ADR-0023). Before this, the daemon answered
    /// nothing to the request (there was none) and outlived the window, so downloads kept running
    /// with no window on screen to stop or watch them.
    #[cfg(windows)]
    #[tokio::test]
    async fn shutdown_request_stops_the_host() {
        let dir = tempfile::tempdir().unwrap();
        let address = format!(r"\\.\pipe\anchor-test-shutdown-{}", std::process::id());
        let config = HostConfig {
            ipc_address: address.clone(),
            auth_token: "test-token".into(),
            data_dir: dir.path().to_path_buf(),
            engine_config: EngineConfig::default(),
        };
        let started = Host::new(config).start().await.unwrap();

        let mut client = HostClient::new(&address, "test-token")
            .connect()
            .await
            .unwrap();
        client.hello().await.unwrap();

        let response = client.send_request(Action::Shutdown).await.unwrap();
        assert!(
            matches!(
                response.result,
                ResponseResult::Ok {
                    data: ResponseData::Empty
                }
            ),
            "the request is answered before the daemon begins to stop: {:?}",
            response.result
        );

        // The server task is the daemon's life. It ends here because the request said so, not
        // because the test asked it to stop.
        tokio::time::timeout(std::time::Duration::from_secs(5), started.stop())
            .await
            .expect("a host that was asked to stop stops")
            .expect("a clean stop");
    }

    /// The race the first version of the shutdown work lost: the pipe serves from the moment its
    /// first instance exists, so a client can say hello and `shutdown` while `Host::start` is still
    /// running. That must read as a clean stop, not as "the IPC server stopped while starting up"
    /// (which is a *bind* failure, and what the old fixed-sleep check called it).
    #[cfg(windows)]
    #[tokio::test]
    async fn shutdown_that_races_startup_is_a_clean_stop() {
        let dir = tempfile::tempdir().unwrap();
        let address = format!(
            r"\\.\pipe\anchor-test-early-shutdown-{}",
            std::process::id()
        );
        let config = HostConfig {
            ipc_address: address.clone(),
            auth_token: "test-token".into(),
            data_dir: dir.path().to_path_buf(),
            engine_config: EngineConfig::default(),
        };

        // Waiting on the pipe, not on `start`: this client is meant to arrive as early as it can,
        // so it retries the connect the way the window's own client does (a `NotFound` is "not up
        // yet"; `connect` only retries the busy case).
        let early = tokio::spawn(async move {
            loop {
                match HostClient::new(&address, "test-token").connect().await {
                    Ok(mut client) => {
                        client.hello().await.unwrap();
                        return client.send_request(Action::Shutdown).await.unwrap();
                    }
                    Err(_) => tokio::time::sleep(std::time::Duration::from_millis(5)).await,
                }
            }
        });

        let handle = Host::new(config)
            .start()
            .await
            .expect("an early stop is not a failed start");
        let response = early.await.unwrap();
        assert!(matches!(
            response.result,
            ResponseResult::Ok {
                data: ResponseData::Empty
            }
        ));

        // The stop happened before anyone waited for it: `stopped()` still fires, at once.
        let mut stopped = handle.stopped();
        tokio::time::timeout(std::time::Duration::from_secs(2), stopped.changed())
            .await
            .expect("a stop that already happened is not waited for")
            .expect("the sender is alive");

        tokio::time::timeout(std::time::Duration::from_secs(5), handle.stop())
            .await
            .expect("a host that was asked to stop stops")
            .expect("a clean stop");
    }

    #[test]
    fn native_messaging_registration_prefers_the_sibling_host() {
        let dir = tempfile::tempdir().unwrap();
        let gui = dir.path().join(if cfg!(windows) {
            "anchor.exe"
        } else {
            "anchor"
        });
        assert!(
            native_host_executable(&gui).is_err(),
            "a GUI with no sibling host must not register itself"
        );

        let host = sibling_executable(&gui, "anchor-host");
        std::fs::write(&host, b"").unwrap();
        assert_eq!(native_host_executable(&gui).unwrap(), host);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Proto(#[from] ProtoError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("engine error: {0}")]
    Engine(#[from] DownloadError),
    #[error("authentication error: {0}")]
    Auth(String),
    /// The daemon answered `no_app`: it is running, but no window is attached to it, so a
    /// browser handoff must start the app instead of queueing where nothing can show it
    /// (ADR-0024 decision 2).
    #[error("no app is attached to the daemon")]
    NoApp,
}

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub ipc_address: String,
    pub auth_token: String,
    pub data_dir: PathBuf,
    pub engine_config: EngineConfig,
}

impl HostConfig {
    pub fn default_data_dir() -> PathBuf {
        #[cfg(windows)]
        {
            if let Ok(appdata) = std::env::var("LOCALAPPDATA") {
                PathBuf::from(appdata).join("anchor")
            } else if let Ok(userprofile) = std::env::var("USERPROFILE") {
                PathBuf::from(userprofile).join(".anchor")
            } else {
                PathBuf::from(".anchor")
            }
        }
        #[cfg(not(windows))]
        {
            if let Ok(home) = std::env::var("HOME") {
                PathBuf::from(home).join(".anchor")
            } else {
                PathBuf::from(".anchor")
            }
        }
    }

    pub fn default_download_dir() -> PathBuf {
        #[cfg(windows)]
        {
            if let Ok(userprofile) = std::env::var("USERPROFILE") {
                let dl = PathBuf::from(userprofile).join("Downloads");
                return dl;
            }
        }
        #[cfg(not(windows))]
        {
            if let Ok(home) = std::env::var("HOME") {
                let dl = PathBuf::from(home).join("Downloads");
                return dl;
            }
        }
        std::env::temp_dir()
    }

    pub fn default_ipc_address() -> String {
        #[cfg(windows)]
        {
            let user = std::env::var("USERNAME").unwrap_or_else(|_| "default".into());
            format!(r"\\.\pipe\anchor-{}", user)
        }
        #[cfg(not(windows))]
        {
            let data_dir = Self::default_data_dir();
            data_dir.join("anchor.sock").to_string_lossy().to_string()
        }
    }

    pub fn load_or_create(
        data_dir: Option<PathBuf>,
        ipc_address: Option<String>,
    ) -> Result<Self, HostError> {
        let data_dir = data_dir.unwrap_or_else(Self::default_data_dir);
        std::fs::create_dir_all(&data_dir)?;
        let ipc_address = ipc_address.unwrap_or_else(Self::default_ipc_address);
        let token_path = data_dir.join("auth_token");
        let auth_token = if token_path.exists() {
            std::fs::read_to_string(&token_path)?.trim().to_string()
        } else {
            use sha2::Digest;
            let mut hasher = sha2::Sha256::new();
            hasher.update(std::process::id().to_le_bytes());
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            hasher.update(now.to_le_bytes());
            hasher.update(data_dir.to_string_lossy().as_bytes());
            let token = format!("{:x}", hasher.finalize());
            std::fs::write(&token_path, &token)?;

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ =
                    std::fs::set_permissions(&token_path, std::fs::Permissions::from_mode(0o600));
            }

            token
        };

        let mut engine_config = EngineConfig::default();
        let accept_invalid = std::env::var("ANCHOR_INSECURE_TLS")
            .or_else(|_| std::env::var("ANCHOR_ACCEPT_INVALID_CERTS"))
            .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
            .unwrap_or(true);
        engine_config.accept_invalid_certs = accept_invalid;

        Ok(Self {
            ipc_address,
            auth_token,
            data_dir,
            engine_config,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SingleInstanceStatus {
    Primary,
    Attached,
}

pub struct Host {
    config: HostConfig,
}

pub struct HostHandle {
    stop_tx: watch::Sender<()>,
    /// The receiver made with the channel, kept so `stopped()` can hand out receivers that still
    /// fire for a stop already asked for (see `stopped`).
    stop_rx: watch::Receiver<()>,
    server_task: tokio::task::JoinHandle<Result<(), HostError>>,
}

impl HostHandle {
    /// Fires when the server stops, whoever asked for it — a `stop()` call or a client's
    /// `shutdown` request (ADR-0023). The daemon's `main` waits on this as well as Ctrl-C, so an
    /// IPC shutdown ends the process instead of leaving it idle with no pipe.
    pub fn stopped(&self) -> watch::Receiver<()> {
        // The receiver the channel was made with, not a fresh `subscribe()`: this one has seen the
        // value only as it was at creation, so `changed()` fires for a stop that happened *before*
        // anyone started waiting. A client's `shutdown` can land while the daemon is still coming
        // up (the first pipe instance serves immediately), and `subscribe()` would then wait for a
        // second stop that never comes, leaving the process alive after it was asked to end.
        self.stop_rx.clone()
    }

    pub async fn stop(self) -> Result<(), HostError> {
        let _ = self.stop_tx.send(());
        match self.server_task.await {
            Ok(res) => res,
            Err(e) => Err(HostError::Io(std::io::Error::other(e.to_string()))),
        }
    }
}

impl Host {
    pub fn new(config: HostConfig) -> Self {
        Self { config }
    }

    /// Checks if a primary instance is already running on the configured IPC address.
    pub async fn check_single_instance(
        config: &HostConfig,
    ) -> Result<SingleInstanceStatus, HostError> {
        let client = HostClient::new(&config.ipc_address, &config.auth_token);
        if let Ok(mut conn) = client.connect().await {
            if conn.hello().await.is_ok() {
                return Ok(SingleInstanceStatus::Attached);
            }
        }
        Ok(SingleInstanceStatus::Primary)
    }

    /// Starts the IPC server and engine.
    pub async fn start(self) -> Result<HostHandle, HostError> {
        let (stop_tx, stop_rx) = watch::channel(());
        let engine = Engine::open(self.config.engine_config.clone(), &self.config.data_dir).await?;
        let start_time = Instant::now();
        let config = self.config;

        // The server keeps its own sender so a `shutdown` request can stop the daemon (ADR-0023);
        // the handle keeps the channel's receiver plus a sender, for `stop()` and `stopped()`.
        let server_stop_tx = stop_tx.clone();
        let server_stop_rx = stop_rx.clone();
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let mut server_task = tokio::spawn(async move {
            run_server(
                config,
                engine,
                start_time,
                server_stop_rx,
                server_stop_tx,
                started_tx,
            )
            .await
        });

        // The server says when it is serving, instead of a fixed sleep being read as the answer.
        // Both halves of that guess were wrong: a slow start looked like a failure, and a client
        // that asked the daemon to stop while it was still coming up looked exactly like one too,
        // because the first pipe instance serves from the moment it exists. What is left here is
        // the real failure — a server task that ends before it can say it is listening, which is a
        // pipe it could not bind.
        let listening = tokio::select! {
            // Biased: when a client asked for `shutdown` before the daemon finished coming up, the
            // server task has already ended *and* the start signal has been sent. Taking the
            // branches in order reads that as what it is — listening, then stopped — instead of
            // letting a coin flip call an honoured shutdown a failed start.
            biased;
            started = started_rx => started.is_ok(),
            _ = &mut server_task => false,
        };
        if !listening {
            return match server_task.await {
                Ok(Ok(())) => Err(HostError::Io(std::io::Error::other(
                    "the IPC server stopped while starting up",
                ))),
                Ok(Err(e)) => Err(e),
                Err(e) => Err(HostError::Io(std::io::Error::other(e.to_string()))),
            };
        }

        Ok(HostHandle {
            stop_tx,
            stop_rx,
            server_task,
        })
    }
}

/// Invariant I9: never let a query string or token reach an error message or a log line.
pub fn redact_url(text: &str) -> String {
    match text.find("://") {
        Some(scheme_end) => {
            let (scheme, rest) = text.split_at(scheme_end + 3);
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '"')
                .unwrap_or(rest.len());
            let authority = &rest[..end];
            match authority.find('?') {
                Some(q) => format!("{scheme}{}?<redacted>", &authority[..q]),
                None => format!("{scheme}{authority}"),
            }
        }
        None => text.to_string(),
    }
}
