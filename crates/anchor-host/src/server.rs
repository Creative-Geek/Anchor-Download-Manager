//! Named-pipe (Windows) and Unix domain socket (macOS/Linux) IPC server loop and per-connection
//! request dispatcher.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use anchor_core::Engine;
use anchor_proto::{Action, Request, Response, ResponseData, decode_message, encode_message};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;

use crate::handlers::{self, PromptQueue};
use crate::{HostConfig, HostError, feed};

/// Listening pipe instances kept ready at all times. A burst of shims connects faster than a
/// single instance can be re-created, and every connect that finds no listening instance fails
/// with ERROR_PIPE_BUSY. A shim that never connects never gets `accepted`, so Chrome downloads
/// natively (BUG-6 round 2).
#[cfg(windows)]
const PIPE_POOL_SIZE: usize = 8;

#[cfg(windows)]
struct PipeServerContext {
    address: String,
    engine: Arc<Engine>,
    token: Arc<String>,
    prompts: Arc<tokio::sync::Mutex<PromptQueue>>,
    gui_connected: Arc<AtomicBool>,
    /// The change feed every subscribed connection joins (docs/protocol.md 2.15).
    feed: feed::FeedHandle,
    start_time: Instant,
    /// Held so a connection serving a `shutdown` request can stop the whole daemon (ADR-0023).
    stop_tx: watch::Sender<()>,
}

#[cfg(windows)]
pub(crate) async fn run_server(
    config: HostConfig,
    engine: Engine,
    start_time: Instant,
    mut stop_rx: watch::Receiver<()>,
    stop_tx: watch::Sender<()>,
    started_tx: tokio::sync::oneshot::Sender<()>,
) -> Result<(), HostError> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let first = ServerOptions::new()
        .first_pipe_instance(true)
        .create(&config.ipc_address)?;
    let engine = Arc::new(engine);
    let prompts = Arc::new(tokio::sync::Mutex::new(PromptQueue::new()));
    let (feed, feed_task) = feed::spawn(engine.clone(), prompts.clone(), stop_rx.clone());
    let ctx = Arc::new(PipeServerContext {
        address: config.ipc_address.clone(),
        engine,
        token: Arc::new(config.auth_token.clone()),
        prompts,
        gui_connected: Arc::new(AtomicBool::new(false)),
        feed,
        start_time,
        stop_tx,
    });

    spawn_pipe_slot(ctx.clone(), first, stop_rx.clone());
    // Listening from here: the bind above is the part that can fail, and it already has. Filling
    // the rest of the pool continues afterwards, so seven slow instances (each has its own retry
    // pace) never hold up the daemon's start.
    let _ = started_tx.send(());
    for _ in 1..PIPE_POOL_SIZE {
        let pipe = create_next_pipe_instance(&ctx.address).await;
        spawn_pipe_slot(ctx.clone(), pipe, stop_rx.clone());
    }

    let _ = stop_rx.changed().await;
    let _ = feed_task.await;
    // Connection tasks hold engine clones of their own and may still be finishing; wait for active
    // job actors to drop their part-file handles and close the database so a stopped host releases
    // both its data and destination directories (`anchor.db` and `*.anchor` included).
    ctx.engine.shutdown_async().await;
    Ok(())
}

/// One listening instance. When it accepts a client it first spawns its replacement, then serves
/// the client, so the pool never drains during a burst.
#[cfg(windows)]
fn spawn_pipe_slot(
    ctx: Arc<PipeServerContext>,
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
    mut stop_rx: watch::Receiver<()>,
) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = stop_rx.changed() => return,
                res = pipe.connect() => match res {
                    Ok(()) => {
                        let next = create_next_pipe_instance(&ctx.address).await;
                        spawn_pipe_slot(ctx.clone(), next, stop_rx.clone());
                        let (reader, writer) = tokio::io::split(pipe);
                        handle_client_connection(
                            reader,
                            writer,
                            ctx.engine.clone(),
                            ctx.token.clone(),
                            ctx.prompts.clone(),
                            ctx.gui_connected.clone(),
                            ctx.feed.clone(),
                            ctx.start_time,
                            ctx.stop_tx.clone(),
                        )
                        .await;
                        return;
                    }
                    Err(e) => {
                        tracing::warn!("Named pipe accept error: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                },
            }
        }
    });
}

/// Creates the next listening instance. A failure here must not end the accept loop: that
/// would stop the daemon serving every later `add_download` while the process keeps running
/// (BUG-6). The first 10 retries come 100 ms apart, then the pace drops to 1 s. The loop does
/// not return until the host is stopped, so a persistent failure is logged, not fatal.
#[cfg(windows)]
async fn create_next_pipe_instance(
    address: &str,
) -> tokio::net::windows::named_pipe::NamedPipeServer {
    use tokio::net::windows::named_pipe::ServerOptions;

    const FAST_RETRIES: u32 = 10;
    let mut attempt: u32 = 0;
    loop {
        match ServerOptions::new().create(address) {
            Ok(pipe) => return pipe,
            Err(e) => {
                attempt = attempt.saturating_add(1);
                let delay = if attempt <= FAST_RETRIES {
                    std::time::Duration::from_millis(100)
                } else {
                    std::time::Duration::from_secs(1)
                };
                tracing::warn!("named pipe instance create failed (attempt {attempt}): {e}");
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// Opens a client connection, retrying ERROR_PIPE_BUSY for a bounded time. The server keeps a
/// pool of listening instances, so busy is transient. Polling is used instead of
/// `WaitNamedPipeW` because the latter needs FFI, and the workspace forbids `unsafe`.
#[cfg(windows)]
pub(crate) async fn open_pipe_client(
    address: &str,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;

    const ERROR_PIPE_BUSY: i32 = 231;
    const BUSY_RETRY_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
    let started = Instant::now();
    loop {
        match ClientOptions::new().open(address) {
            Ok(client) => return Ok(client),
            Err(e)
                if e.raw_os_error() == Some(ERROR_PIPE_BUSY)
                    && started.elapsed() < BUSY_RETRY_BUDGET =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            Err(e) => return Err(e),
        }
    }
}

#[cfg(unix)]
pub(crate) async fn run_server(
    config: HostConfig,
    engine: Engine,
    start_time: Instant,
    mut stop_rx: watch::Receiver<()>,
    stop_tx: watch::Sender<()>,
    started_tx: tokio::sync::oneshot::Sender<()>,
) -> Result<(), HostError> {
    use tokio::net::UnixListener;

    let path = std::path::Path::new(&config.ipc_address);
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let listener = UnixListener::bind(path)?;
    // Listening from here: the bind above is the part that can fail, and it already has.
    let _ = started_tx.send(());
    let engine = Arc::new(engine);
    let token = Arc::new(config.auth_token.clone());
    let prompts = Arc::new(tokio::sync::Mutex::new(PromptQueue::new()));
    let gui_connected = Arc::new(AtomicBool::new(false));
    let (feed, feed_task) = feed::spawn(engine.clone(), prompts.clone(), stop_rx.clone());

    loop {
        tokio::select! {
            _ = stop_rx.changed() => break,
            res = listener.accept() => {
                match res {
                    Ok((stream, _)) => {
                        let eng = engine.clone();
                        let tok = token.clone();
                        let prm = prompts.clone();
                        let gui = gui_connected.clone();
                        let fd = feed.clone();
                        let stop = stop_tx.clone();
                        tokio::spawn(async move {
                            let (reader, writer) = stream.into_split();
                            handle_client_connection(
                                reader,
                                writer,
                                eng,
                                tok,
                                prm,
                                gui,
                                fd,
                                start_time,
                                stop,
                            )
                            .await;
                        });
                    }
                    Err(e) => {
                        tracing::warn!("Unix socket accept error: {e}");
                        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                    }
                }
            }
        }
    }
    let _ = feed_task.await;
    // Connection tasks hold engine clones of their own and may still be finishing; wait for active
    // job actors to drop their part-file handles and close the database so a stopped host releases
    // both its data and destination directories (`anchor.db` and `*.anchor` included).
    engine.shutdown_async().await;
    let _ = std::fs::remove_file(path);
    Ok(())
}

/// How many requests one connection may have in flight at once. The read loop stops taking new
/// lines while the bound is full, so a client that floods a slow action cannot grow tasks (or the
/// replies waiting to be written) without limit.
const MAX_IN_FLIGHT_REQUESTS: usize = 32;

#[allow(clippy::too_many_arguments)]
async fn handle_client_connection<R, W>(
    reader: R,
    writer: W,
    engine: Arc<Engine>,
    expected_token: Arc<String>,
    prompts: Arc<tokio::sync::Mutex<PromptQueue>>,
    gui_connected: Arc<AtomicBool>,
    feed: feed::FeedHandle,
    start_time: Instant,
    stop_tx: watch::Sender<()>,
) where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    tracing::debug!("New IPC client connection accepted");
    let mut lines = BufReader::new(reader).lines();
    let mut authenticated = false;
    let mut is_gui = false;
    // Set once the connection asks for change frames (`subscribe`); it is how the feed sends
    // `jobs_changed` to this connection, through the same writer as its replies.
    let mut subscription: Option<u64> = None;

    // One writer for the whole connection: requests are served concurrently now, so two tasks
    // must never interleave bytes on the same pipe. A writer that fails means the client is gone
    // and ends the read loop below.
    let (reply_tx, mut reply_rx) = tokio::sync::mpsc::channel::<String>(MAX_IN_FLIGHT_REQUESTS);
    let (writer_done_tx, mut writer_done_rx) = tokio::sync::oneshot::channel::<()>();
    let writer_task = tokio::spawn(async move {
        let mut writer = writer;
        while let Some(encoded) = reply_rx.recv().await {
            if writer.write_all(encoded.as_bytes()).await.is_err() || writer.flush().await.is_err()
            {
                break;
            }
        }
        let _ = writer_done_tx.send(());
    });

    // Requests on one connection are served concurrently (a slow `probe` must not starve
    // `list_jobs`, `set_settings` or `check_target` behind it); the semaphore is the bound.
    let permits = Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT_REQUESTS));
    let mut requests = tokio::task::JoinSet::new();
    let mut stopping = false;

    loop {
        let line = tokio::select! {
            biased;
            _ = &mut writer_done_rx => break,
            line = lines.next_line() => match line {
                Ok(Some(line)) => line,
                _ => break,
            },
        };

        let req: Request = match decode_message(&line) {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("Failed to decode IPC message: {e}");
                let err_resp = Response::error("unknown", format!("Invalid request: {e}"));
                if let Ok(encoded) = encode_message(&err_resp) {
                    let _ = reply_tx.send(encoded).await;
                }
                continue;
            }
        };

        // `hello` and the auth gate own the connection's own state, so they stay in the read
        // loop; everything past them runs in a task.
        if let Action::Hello {
            token,
            client_version,
        } = &req.action
        {
            let handshake = handlers::handshake(
                &req.id,
                token,
                client_version,
                &expected_token,
                &gui_connected,
                start_time,
            );
            authenticated = authenticated || handshake.authenticated;
            is_gui = is_gui || handshake.is_gui;
            if let Ok(encoded) = encode_message(&handshake.response) {
                let _ = reply_tx.send(encoded).await;
            }
            continue;
        }

        if !authenticated {
            tracing::warn!("IPC request rejected: client not authenticated");
            let err_resp =
                Response::error(&req.id, "Unauthorized: must handshake with hello first");
            if let Ok(encoded) = encode_message(&err_resp) {
                let _ = reply_tx.send(encoded).await;
            }
            continue;
        }

        // `subscribe` joins this connection to the change feed, so it needs the connection's own
        // reply channel and stays in the read loop, like `hello`. Asking twice is harmless: the
        // newest registration wins and the old one is dropped.
        if matches!(req.action, Action::Subscribe) {
            if let Some(old) = subscription.replace(feed.subscribe(reply_tx.clone())) {
                feed.unsubscribe(old);
            }
            let response = Response::ok(&req.id, ResponseData::Empty);
            if let Ok(encoded) = encode_message(&response) {
                let _ = reply_tx.send(encoded).await;
            }
            continue;
        }

        if matches!(req.action, Action::Shutdown) {
            // The answer goes out first, so a client sees what its request did; then the whole
            // daemon stops (ADR-0023). A client that closed its side already cannot take the
            // answer, and the request stands regardless — hence this queue-then-stop order
            // rather than a check on the write's outcome.
            let response = Response::ok(&req.id, ResponseData::Empty);
            if let Ok(encoded) = encode_message(&response) {
                let _ = reply_tx.send(encoded).await;
            }
            tracing::info!("shutdown request accepted; stopping");
            stopping = true;
            break;
        }

        let Ok(permit) = permits.clone().acquire_owned().await else {
            break;
        };
        let engine = engine.clone();
        let prompts = prompts.clone();
        let gui_connected = gui_connected.clone();
        let feed = feed.clone();
        let reply_tx = reply_tx.clone();
        requests.spawn(async move {
            let _permit = permit;
            let response = handlers::process_request(&req, &engine, &prompts, &gui_connected).await;
            if let Ok(encoded) = encode_message(&response) {
                let _ = reply_tx.send(encoded).await;
            }
            // Only after this request's own answer is queued: the feed writes into the same
            // channel, and poking first let a `prompt_available` frame overtake the `pop_prompt`
            // answer that caused it (P-23). The command may have settled jobs; the feed samples
            // once and turns a real change into a frame rather than making every client ask.
            if feed::settles_jobs(&req.action) {
                feed.poke();
            }
        });
    }

    // In-flight handlers end here (dropping the set aborts them — the connection is over, so
    // nobody is waiting for those answers), then the writer drains what is already queued, and
    // only after that does a `shutdown` stop the daemon: the answer precedes the stop.
    drop(requests);
    // Leave the feed before the writer can end: the feed holds a sender for this connection,
    // and the writer only stops once every sender is gone.
    if let Some(id) = subscription.take() {
        feed.unsubscribe(id);
    }
    drop(reply_tx);
    let _ = writer_task.await;
    if stopping {
        let _ = stop_tx.send(());
    }
    if is_gui {
        gui_connected.store(false, Ordering::SeqCst);
        tracing::info!("GUI client disconnected");
    }
    tracing::debug!("IPC client connection closed");
}
