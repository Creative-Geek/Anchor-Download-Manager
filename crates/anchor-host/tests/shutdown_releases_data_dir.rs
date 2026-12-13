//! A stopped host must let go of its data directory.
//!
//! On Windows a removal fails while `anchor.db` is still open, and `tempfile` swallows that
//! failure: every host test that connected a client left its scratch directory behind in %TEMP%
//! (thousands accumulated). The engine is shared with connection tasks that outlive `stop()`, so
//! the host closes the database on its stop path instead of waiting for the last handle to drop.

use anchor_core::EngineConfig;
use anchor_host::{Host, HostClient, HostConfig};

fn test_ipc_address(test_name: &str) -> String {
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\anchor-test-{}-{}", test_name, std::process::id())
    }
    #[cfg(unix)]
    {
        std::env::temp_dir()
            .join(format!(
                "anchor-test-{}-{}.sock",
                test_name,
                std::process::id()
            ))
            .to_string_lossy()
            .into_owned()
    }
}

#[tokio::test]
async fn stopping_the_host_releases_its_data_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_path_buf();
    let config = HostConfig {
        ipc_address: test_ipc_address("release"),
        auth_token: "release-test-token".into(),
        data_dir: path.clone(),
        engine_config: EngineConfig::default(),
    };

    let handle = Host::new(config.clone()).start().await.unwrap();
    // The leak only showed up once a client had connected: serving a connection is what keeps an
    // engine clone alive past `stop()`.
    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    {
        let mut conn = client.connect().await.unwrap();
        conn.hello().await.unwrap();
    }
    handle.stop().await.unwrap();

    // The scratch-dir cleanup runs as soon as the test body ends, so the release must have
    // happened by the time `stop()` returns — no settling time, or the leak comes back.
    let removed = std::fs::remove_dir_all(&path);
    assert!(
        removed.is_ok(),
        "a stopped host still holds its data directory: {removed:?}"
    );
}

#[tokio::test]
async fn stopping_the_host_with_active_download_releases_data_and_dest_directories() {
    use std::time::Duration;

    use anchor_testkit::ChaosServer;

    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("shutdown-active.bin")
        .size(16 * 1024 * 1024)
        .seed(31)
        .per_conn_rate(2 * 1024 * 1024)
        .build();

    let data_dir = tempfile::tempdir().unwrap();
    let data_path = data_dir.path().to_path_buf();
    let dest_dir = tempfile::tempdir().unwrap();
    let dest_path = dest_dir.path().to_path_buf();

    let config = HostConfig {
        ipc_address: test_ipc_address("release_active"),
        auth_token: "release-active-token".into(),
        data_dir: data_path.clone(),
        engine_config: EngineConfig::default(),
    };

    let handle = Host::new(config.clone()).start().await.unwrap();
    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let job_id = conn
        .add_job_ext(
            res.url(),
            Some(dest_path.to_string_lossy().into_owned()),
            Some("shutdown-active.bin".into()),
            false,
        )
        .await
        .unwrap();

    // Wait until the active transfer actually creates and writes to its part file on disk.
    let part = dest_path.join(format!("{job_id}.anchor"));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Ok(jobs) = conn.list_jobs().await {
            if jobs.iter().any(|j| j.id == job_id && j.downloaded > 0) && part.exists() {
                break;
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "active download never opened {part:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    drop(conn);
    handle.stop().await.unwrap();

    let removed_data = std::fs::remove_dir_all(&data_path);
    assert!(
        removed_data.is_ok(),
        "a stopped host still holds its data directory: {removed_data:?}"
    );
    let removed_dest = std::fs::remove_dir_all(&dest_path);
    assert!(
        removed_dest.is_ok(),
        "a stopped host still holds the download part file: {removed_dest:?}"
    );
}
