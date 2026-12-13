//! The engine's public API and the state every surface shares (plan 3.3, ADR-0013).
//!
//! Split out of `lib.rs` in R5 as a pure move: `Engine` itself, the
//! life that owns its shutdown, the in-flight add registry and the accessors. The behaviour
//! lives in the sibling modules: `probe`, `transfer`, `queue`, `jobs` and `settings`.

use super::*;

mod jobs;
mod probe;
mod queue;
mod settings;
mod transfer;

pub(crate) use probe::{headers_for_hop, parse_unsatisfied_total};
pub(crate) use queue::{active_job_count, promote_queued};
pub use settings::read_persisted_setting;

/// An add is identified by its URL and destination folder.
type InflightKey = (String, PathBuf);
type InflightResult = Result<JobHandle, DownloadError>;
/// Adds that are still creating their job (BUG-6). Std mutex: it is held only for map
/// operations, never across an await, and the guard's `Drop` must be able to lock it.
type InflightMap = Arc<
    std::sync::Mutex<
        std::collections::HashMap<InflightKey, watch::Receiver<Option<InflightResult>>>,
    >,
>;

/// Held by the add that is creating a job. Concurrent adds of the same key wait on the
/// channel and receive the same outcome. Dropping the guard removes the map entry, on success,
/// failure, or cancellation, so the map only ever holds adds that are running (I8).
struct InflightGuard {
    key: InflightKey,
    map: InflightMap,
    tx: watch::Sender<Option<InflightResult>>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut map = self.map.lock().unwrap_or_else(|p| p.into_inner());
        map.remove(&self.key);
    }
}

/// A follower gets the leader's outcome. If the leader was cancelled before it finished,
/// the sender is gone and the follower reports an error rather than waiting forever.
async fn share_inflight(mut rx: watch::Receiver<Option<InflightResult>>) -> InflightResult {
    let abandoned = || DownloadError::Io("in-flight add was abandoned".into());
    let settled = rx
        .wait_for(Option::is_some)
        .await
        .map_err(|_| abandoned())?;
    match settled.as_ref() {
        Some(result) => result.clone(),
        None => Err(abandoned()),
    }
}

#[derive(Clone)]
pub struct Engine {
    // R5: `pub(crate)` like `global_limiter` below - the move out of `lib.rs` made the crate
    // root a sibling rather than a parent, so the private-in-root visibility is made explicit.
    pub(crate) config: EngineConfig,
    client: Client,
    store: Option<store::Store>,
    jobs: job::JobMap,
    inflight: InflightMap,
    /// Aggregate speed cap shared by every job. Always present; rate 0 = unlimited, so the
    /// runtime setter has something to change (ADR-0015).
    pub(crate) global_limiter: limiter::SharedLimiter,
    /// Runtime-changeable limits (ADR-0013): atomics, so readers never lock.
    knobs: Arc<RuntimeKnobs>,
    /// Wakes `progress_feed` subscribers whenever any job publishes a snapshot (ADR-0032).
    /// The value is only a counter; readers take the state from `snapshot`.
    progress: watch::Sender<u64>,
    /// Present only while a caller holds the engine. Job actors get a clone with this set to
    /// `None`, so an actor never keeps the engine (and its database) alive by itself.
    pub(crate) life: Option<Arc<EngineLife>>,
}

/// Owns the engine's shutdown. When the last user-facing `Engine` handle drops, the stop
/// channel closes, every actor exits, and the persister thread is closed and joined.
/// `drop(engine)` is therefore a real shutdown, which R6 depends on.
pub(crate) struct EngineLife {
    pub(crate) stop: watch::Sender<()>,
    // Behind locks so shutdown can run from a shared handle, not only from the last drop: the
    // host stops while its connection tasks still hold engine clones, and the database file has
    // to be closed there and then (a stopped daemon must release its data directory).
    store: std::sync::Mutex<Option<store::StoreOwner>>,
    sched: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
    // Each spawned job actor clones `actor_tx`; closing the template sender and draining
    // `actor_rx` lets async shutdown wait until every actor and writer drops its file handles
    // before closing `anchor.db`.
    actor_tx: std::sync::Mutex<Option<tokio::sync::mpsc::Sender<()>>>,
    actor_rx: tokio::sync::Mutex<Option<tokio::sync::mpsc::Receiver<()>>>,
}

impl EngineLife {
    /// Returns a drop guard held by each spawned actor so `shutdown_async` can await their exit.
    pub(crate) fn actor_guard(&self) -> Option<tokio::sync::mpsc::Sender<()>> {
        self.actor_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Signals background work to stop and aborts the scheduler without blocking.
    fn begin_stop(&self) {
        // Wake every actor before closing the persister. Receivers exit on this version change.
        let _ = self.stop.send(());
        let _ = self
            .actor_tx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(sched) = self
            .sched
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            sched.abort();
        }
    }

    /// Stops the engine's background work and closes the persister. Idempotent; every later call
    /// is a no-op.
    fn close(&self) {
        self.begin_stop();
        if let Some(owner) = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            owner.close();
        }
    }

    /// Stops background work, waits briefly for spawned actors and their file writers to exit,
    /// then closes the SQLite persister so both data and destination folders are unlocked.
    async fn close_async(&self) {
        self.begin_stop();
        if let Some(mut rx) = self.actor_rx.lock().await.take() {
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                while rx.recv().await.is_some() {}
            })
            .await;
        }
        if let Some(owner) = self
            .store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            owner.close();
        }
    }
}

impl Drop for EngineLife {
    fn drop(&mut self) {
        self.close();
    }
}

/// Bound on TCP and TLS connection setup. Stalls after connect are covered by `PROBE_BUDGET`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Builds the HTTP client every transfer shares.
///
/// HTTP/1.1 only, deliberately (ADR-0096): HTTP/2 is never offered, and an HTTP/2 connection
/// would multiplex every range worker onto one
/// TCP socket, so a CDN that shapes bandwidth per connection caps the whole job at one
/// connection's budget. HTTP/1.1 keeps one in-flight range per socket.
///
/// The keep-alive pool stays. hyper only returns a connection to it after the response body is
/// fully consumed, and the transfer worker drops a stream it stopped reading early, so a reused
/// socket is a clean one. That keeps the warm-socket handoff for the next slice without
/// taking on per-request socket teardown.
fn client_builder(config: &EngineConfig) -> reqwest::ClientBuilder {
    // Redirects are followed by hand: we need the hop count and the final URL for
    // filename resolution, and `reqwest`'s own loop hides both.
    // No client-wide `.timeout()`: `send` is shared with body transfers (`transfer`), and a
    // total timeout would kill every long download. Stalled probes are bounded by
    // `PROBE_BUDGET` instead (BUG-6). Only the connect phase gets its own limit here.
    let mut builder = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("AnchorDownloader/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(CONNECT_TIMEOUT)
        .http1_only();

    let insecure_env = std::env::var("ANCHOR_INSECURE_TLS")
        .or_else(|_| std::env::var("ANCHOR_ACCEPT_INVALID_CERTS"))
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);

    if insecure_env || config.accept_invalid_certs {
        builder = builder.danger_accept_invalid_certs(true);
    }

    builder
}

fn build_client(config: &EngineConfig) -> Client {
    client_builder(config)
        .build()
        .unwrap_or_else(|_| Client::new())
}

impl Engine {
    pub fn new(config: EngineConfig) -> Self {
        let client = build_client(&config);

        let global_rate = config.global_speed_limit.unwrap_or(0);
        let global_limiter =
            limiter::SharedLimiter::new(global_rate, global_rate.saturating_mul(2));
        let knobs = Arc::new(RuntimeKnobs::from_config(&config));
        // No receiver is kept: the count is a wake signal, and `subscribe` hands out new
        // receivers without needing a live one (ADR-0032).
        let (progress, _) = watch::channel(0u64);

        Self {
            config,
            knobs,
            client,
            store: None,
            jobs: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
            inflight: Arc::new(std::sync::Mutex::new(std::collections::HashMap::new())),
            global_limiter,
            progress,
            life: None,
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Signals `progress_feed` subscribers that a job published a new snapshot (ADR-0032).
    ///
    /// Every job calls this from `publish`, so wakes land on progress steps (256 KiB written)
    /// and on state changes. The bump happens under the watch lock, so concurrent jobs cannot
    /// lose a wake.
    pub(crate) fn note_published(&self) {
        self.progress
            .send_modify(|version| *version = version.wrapping_add(1));
    }

    /// Connections currently allowed for one job (ADR-0010 budget sharing, ADR-0013 runtime).
    pub fn job_connection_limit(&self) -> usize {
        let max_jobs = self.knobs.max_concurrent_jobs().max(1);
        let per_job = self.knobs.global_max_conns() / max_jobs;
        per_job.max(1).min(self.knobs.max_conns_per_file())
    }

    /// Live runtime knobs (ADR-0013). Cloning the `Arc` is how background tasks read them.
    pub fn knobs(&self) -> Arc<RuntimeKnobs> {
        self.knobs.clone()
    }

    /// Connections a single download may use (the persisted "Connections per file").
    pub fn max_conns_per_file(&self) -> usize {
        self.knobs.max_conns_per_file()
    }

    /// Maximum concurrent active downloads currently in effect.
    pub fn max_concurrent_jobs(&self) -> usize {
        self.knobs.max_concurrent_jobs()
    }

    /// The global speed cap currently in effect, in bytes per second (0 = unlimited). Reads
    /// the live limiter, so it proves a `set_setting` change actually landed (ADR-0015).
    pub fn global_speed_limit(&self) -> u64 {
        self.global_limiter.rate()
    }

    /// Opens (or creates) the persistent engine rooted at `data_dir` (plan section 5).
    /// On startup it restores jobs from SQLite; jobs left mid-flight become `Paused`
    /// (plan 4.6), and any `request_context` secrets are purged (I9).
    pub async fn open(
        config: EngineConfig,
        data_dir: impl Into<PathBuf>,
    ) -> Result<Self, DownloadError> {
        let owner = store::StoreOwner::open(&data_dir.into())?;
        let store = owner.store();
        let mut engine = Self::new(config);
        let (stop, stop_rx) = watch::channel(());
        engine.store = Some(store.clone());
        // Apply persisted settings before anything is queued (SET1, ADR-0013).
        engine.load_persisted_settings()?;

        let sched_jobs = engine.jobs.clone();
        let sched_knobs = engine.knobs.clone();
        let mut sched_stop = stop_rx.clone();
        let sched = tokio::spawn(async move {
            loop {
                promote_queued(&sched_jobs, sched_knobs.max_concurrent_jobs()).await;
                tokio::select! {
                    biased;
                    _ = sched_stop.changed() => break,
                    _ = tokio::time::sleep(tokio::time::Duration::from_millis(50)) => {},
                }
            }
        });

        let (actor_tx, actor_rx) = tokio::sync::mpsc::channel(1);
        engine.life = Some(Arc::new(EngineLife {
            stop,
            store: std::sync::Mutex::new(Some(owner)),
            sched: std::sync::Mutex::new(Some(sched)),
            actor_tx: std::sync::Mutex::new(Some(actor_tx)),
            actor_rx: tokio::sync::Mutex::new(Some(actor_rx)),
        }));
        let restored = store.load_all()?;
        for stored in restored {
            let _ = job::spawn_restored(engine.clone(), store.clone(), engine.jobs.clone(), stored)
                .await?;
        }
        Ok(engine)
    }

    /// Stops background work and closes the database now, rather than when the last handle drops.
    /// A host whose connection tasks still hold engine clones calls this on its stop path, so a
    /// stopped host releases its data directory instead of pinning `anchor.db` open. Idempotent;
    /// engines created without a data directory (actors, tests) have nothing to close.
    pub fn shutdown(&self) {
        if let Some(life) = &self.life {
            life.close();
        }
    }

    /// Stops background work, waits for active job actors and file writers to drop their open
    /// handles, and then closes the database.
    pub async fn shutdown_async(&self) {
        if let Some(life) = &self.life {
            life.close_async().await;
        }
    }

    /// Where the engine keeps its job database inside `data_dir`. Public so tests and tools
    /// can locate it without guessing the file name.
    pub fn database_path(data_dir: &Path) -> PathBuf {
        data_dir.join("anchor.db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The regression that started this: an HTTP/2-capable CDN put every range worker on one TCP
    /// connection. The builder's debug output states the version preference, so a unit test can
    /// fail if `http1_only` is ever removed (ADR-0096).
    #[test]
    fn the_transfer_client_is_http1_only() {
        let debug = format!("{:?}", client_builder(&EngineConfig::default()));
        assert!(
            debug.contains("http1_only: true"),
            "the transfer client must force HTTP/1.1: {debug}"
        );
    }
}
