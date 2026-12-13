//! BUG-6 round 2: pipe-level enqueue storm. Many shims add the same stalled URL at once; the
//! daemon must keep answering new clients while the storm's single probe is in flight.
//!
//! WRITTEN BEFORE IMPLEMENTATION (AGENTS.md "tests first").

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anchor_core::EngineConfig;
use anchor_host::{Host, HostClient, HostConfig};
use tokio::net::TcpListener;

fn test_ipc_address(test_name: &str) -> String {
    #[cfg(windows)]
    {
        format!(
            r"\\.\pipe\anchor-test-storm-{}-{}",
            test_name,
            std::process::id()
        )
    }
    #[cfg(unix)]
    {
        std::env::temp_dir()
            .join(format!(
                "anchor-test-storm-{}-{}.sock",
                test_name,
                std::process::id()
            ))
            .to_string_lossy()
            .into_owned()
    }
}

/// Accepts every connection, counts it, and never answers.
async fn spawn_counting_blackhole() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
    });
    (format!("http://{addr}/storm.bin"), accepted)
}

/// Opens a fresh pipe client and completes the hello handshake, bounded by 2 s.
async fn fresh_hello(address: &str, token: &str) -> Result<(), String> {
    let work = async {
        let mut client = HostClient::new(address, token)
            .connect()
            .await
            .map_err(|e| format!("connect: {e}"))?;
        client.hello().await.map_err(|e| format!("hello: {e}"))?;
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(2), work)
        .await
        .unwrap_or_else(|_| Err("hello timed out after 2 s".into()))
}

/// One shim's worth of work: connect, hello, add. Returns the add's outcome as text so the
/// test can tell a connect failure (never reached the daemon) from a stalled-probe reply.
async fn storm_add(address: String, token: String, url: String, dest: String) -> String {
    let mut client = match HostClient::new(address, token).connect().await {
        Ok(c) => c,
        Err(e) => return format!("connect failed: {e}"),
    };
    if let Err(e) = client.hello().await {
        return format!("hello failed: {e}");
    }
    match client.add_job_with_options(&url, Some(dest)).await {
        Ok(job_id) => format!("job {job_id}"),
        Err(e) => format!("add failed: {e}"),
    }
}

#[tokio::test]
async fn daemon_stays_responsive_under_pipe_enqueue_storm() {
    let dir = tempfile::tempdir().unwrap();
    let address = test_ipc_address("storm");
    let token = "test-auth-storm-secret";
    let config = HostConfig {
        ipc_address: address.clone(),
        auth_token: token.into(),
        data_dir: dir.path().to_path_buf(),
        engine_config: EngineConfig::default(),
    };
    let handle = Host::new(config).start().await.unwrap();
    let (blackhole, probes_seen) = spawn_counting_blackhole().await;
    let dest = dir.path().join("out").to_string_lossy().into_owned();

    let storm: Vec<_> = (0..50)
        .map(|_| {
            tokio::spawn(storm_add(
                address.clone(),
                token.into(),
                blackhole.clone(),
                dest.clone(),
            ))
        })
        .collect();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut n = 0u32;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        n += 1;
        if let Err(e) = fresh_hello(&address, token).await {
            panic!("liveness hello {n} failed during the storm: {e}");
        }
    }

    let mut outcomes = Vec::new();
    for task in storm {
        let outcome = tokio::time::timeout(Duration::from_secs(35), task)
            .await
            .expect("every storm add must get a reply within 35 s")
            .expect("storm task must not panic");
        outcomes.push(outcome);
    }
    let not_shared: Vec<_> = outcomes
        .iter()
        .filter(|o| !o.contains("timed out"))
        .collect();
    assert!(
        not_shared.is_empty(),
        "{} of 50 storm adds did not share the stalled probe's outcome; first: {:?}",
        not_shared.len(),
        not_shared.first()
    );
    assert_eq!(
        probes_seen.load(Ordering::SeqCst),
        1,
        "50 adds of one URL must issue exactly one probe"
    );

    handle.stop().await.unwrap();
}
