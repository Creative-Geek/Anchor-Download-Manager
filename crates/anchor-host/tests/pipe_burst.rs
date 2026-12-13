//! BUG-6 round 2 (T6): a burst of shims must all reach the daemon. Named pipes answer
//! ERROR_PIPE_BUSY when no listening instance is free, and a shim that never connects never
//! gets `accepted`, so Chrome downloads natively. WRITTEN BEFORE IMPLEMENTATION (expected to
//! fail today). Windows only.

#![cfg(windows)]

use std::time::Duration;

use anchor_core::EngineConfig;
use anchor_host::{Host, HostClient, HostConfig};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pipe_accepts_burst_of_fifty_concurrent_clients() {
    let dir = tempfile::tempdir().unwrap();
    let address = format!(r"\\.\pipe\anchor-test-burst-{}", std::process::id());
    let token = "test-auth-burst-secret";
    let config = HostConfig {
        ipc_address: address.clone(),
        auth_token: token.into(),
        data_dir: dir.path().to_path_buf(),
        engine_config: EngineConfig::default(),
    };
    let handle = Host::new(config).start().await.unwrap();

    let clients: Vec<_> = (0..50)
        .map(|_| {
            let address = address.clone();
            tokio::spawn(async move {
                tokio::time::timeout(Duration::from_secs(5), async {
                    let mut client = HostClient::new(address, token)
                        .connect()
                        .await
                        .map_err(|e| format!("connect: {e}"))?;
                    client.hello().await.map_err(|e| format!("hello: {e}"))?;
                    Ok::<(), String>(())
                })
                .await
                .unwrap_or_else(|_| Err("no hello reply within 5 s".into()))
            })
        })
        .collect();

    let mut failures = Vec::new();
    for (i, task) in clients.into_iter().enumerate() {
        if let Err(e) = task.await.expect("burst client task must not panic") {
            failures.push(format!("client {i}: {e}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of 50 burst clients failed; first: {:?}",
        failures.len(),
        failures.first()
    );

    handle.stop().await.unwrap();
}
