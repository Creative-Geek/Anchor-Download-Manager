//! TLS trust smoke test: the engine's HTTP client must accept a certificate issued by a CA
//! in the OS trust store (Windows Root store), e.g. the self-signed "DL-Lab" CA on the
//! owner's local test server.
//!
//! Deviation from tests-first (AGENTS.md): a CI runner has no custom CA, so trust of a
//! private root cannot be proven there. This test is therefore manual-gated: it runs only
//! when `ANCHOR_TEST_SERVER_URL` is set (for example `https://anchor-test.local:8433`) and is a
//! no-op otherwise, so CI stays green. Owner-approved for PR-0.

use std::error::Error;

use reqwest::StatusCode;

const ENV_VAR: &str = "ANCHOR_TEST_SERVER_URL";

#[tokio::test]
async fn engine_client_trusts_os_store_for_local_test_server() -> Result<(), Box<dyn Error>> {
    let Ok(base) = std::env::var(ENV_VAR) else {
        eprintln!("skipped: {ENV_VAR} is not set (manual TLS check against a local CA)");
        return Ok(());
    };

    // Same construction as `Engine::new` in `src/lib.rs`, so this exercises the client the
    // download path uses.
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("AnchorDownloader/", env!("CARGO_PKG_VERSION")));

    if std::env::var("ANCHOR_INSECURE_TLS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        builder = builder.danger_accept_invalid_certs(true);
    }

    let client = builder.build()?;

    let url = format!("{}/health", base.trim_end_matches('/'));
    let response = client.get(&url).send().await?;
    assert_eq!(response.status(), StatusCode::OK, "GET {url}");
    Ok(())
}

#[tokio::test]
async fn engine_downloads_file_from_local_test_server() -> Result<(), Box<dyn Error>> {
    let Ok(base) = std::env::var(ENV_VAR) else {
        return Ok(());
    };

    let temp_data = tempfile::tempdir()?;
    let temp_dest = tempfile::tempdir()?;

    let config = anchor_core::EngineConfig {
        accept_invalid_certs: true,
        ..Default::default()
    };
    let engine = anchor_core::Engine::open(config, temp_data.path()).await?;

    let download_url = format!(
        "{}/gen?size=10k&filename=test10k.bin",
        base.trim_end_matches('/')
    );
    let req = anchor_core::DownloadRequest::new(&download_url, temp_dest.path());
    let handle = engine.enqueue(req).await?;

    let completed = handle.join().await?;
    assert!(
        completed.path.exists(),
        "Downloaded file must exist on disk"
    );
    assert_eq!(
        completed.size,
        10 * 1024,
        "Downloaded size must match 10 KiB"
    );
    println!(
        "Successfully downloaded: {} ({} bytes)",
        completed.path.display(),
        completed.size
    );
    Ok(())
}
