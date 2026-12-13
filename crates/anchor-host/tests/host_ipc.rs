//! Integration tests for `anchor-host` IPC server and single-instance architecture.
//!
//! Follows ADR-0011.

use std::time::Duration;

use anchor_core::EngineConfig;
use anchor_host::{Host, HostConfig, SingleInstanceStatus};
use anchor_proto::{Action, ResponseData};
use anchor_testkit::{ChaosServer, KIB, verify_file};

fn test_ipc_address(test_name: &str) -> String {
    #[cfg(windows)]
    {
        format!(r"\\.\pipe\anchor-test-{}-{}", test_name, std::process::id())
    }
    #[cfg(unix)]
    {
        let dir = std::env::temp_dir();
        dir.join(format!(
            "anchor-test-{}-{}.sock",
            test_name,
            std::process::id()
        ))
        .to_string_lossy()
        .into_owned()
    }
}

fn test_config(test_name: &str, data_dir: &std::path::Path) -> HostConfig {
    HostConfig {
        ipc_address: test_ipc_address(test_name),
        auth_token: "test-auth-secret-123".into(),
        data_dir: data_dir.to_path_buf(),
        engine_config: EngineConfig::default(),
    }
}

#[tokio::test]
async fn ipc_server_starts_and_handshakes_with_valid_token() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("handshake", dir.path());
    let client_cfg = config.clone();

    let host = Host::new(config);
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&client_cfg.ipc_address, &client_cfg.auth_token);
    let mut conn = client.connect().await.unwrap();

    let hello_res = conn.hello().await.unwrap();
    match hello_res {
        ResponseData::Hello { host_version, .. } => {
            assert!(!host_version.is_empty());
        }
        _ => panic!("unexpected response data"),
    }

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_rejects_unauthorized_token() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("unauthorized", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, "invalid-token");
    let conn_res = client.connect().await;

    if let Ok(mut conn) = conn_res {
        let hello_res = conn.hello().await;
        assert!(hello_res.is_err(), "server must reject invalid auth token");
    }

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_settings_round_trip_and_auth_gate() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("settings", dir.path());
    let dir_str = dir.path().to_string_lossy().into_owned();

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);

    // Without the handshake the host rejects the action.
    let mut anon = client.connect().await.unwrap();
    assert!(
        anon.get_settings().await.is_err(),
        "get_settings must require the handshake"
    );

    // After the handshake, the engine defaults come back.
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();
    let defaults = conn.get_settings().await.unwrap();
    let engine_defaults = EngineConfig::default();
    assert_eq!(defaults.max_conns_per_file, engine_defaults.max_conns);
    assert_eq!(
        defaults.max_concurrent_jobs,
        engine_defaults.max_concurrent_jobs
    );
    assert_eq!(defaults.default_download_dir, None);
    assert!(!defaults.debug_mode);

    // A change is persisted and echoed back as the effective values.
    let applied = conn
        .set_settings(anchor_proto::SettingsDto {
            max_conns_per_file: 4,
            max_concurrent_jobs: 2,
            default_download_dir: Some(dir_str.clone()),
            speed_limit_global: 4 * 1024 * 1024,
            debug_mode: true,
            start_immediately: true,
        })
        .await
        .unwrap();
    assert_eq!(applied.max_conns_per_file, 4);
    assert_eq!(applied.max_concurrent_jobs, 2);
    assert_eq!(
        applied.default_download_dir.as_deref(),
        Some(dir_str.as_str())
    );
    assert_eq!(applied.speed_limit_global, 4 * 1024 * 1024);
    assert!(applied.debug_mode);

    // A second client sees exactly the same host-owned values.
    let mut second = client.connect().await.unwrap();
    second.hello().await.unwrap();
    let seen = second.get_settings().await.unwrap();
    assert_eq!(
        seen, applied,
        "settings are host-owned and shared by every client"
    );

    handle.stop().await.unwrap();
}

/// The per-download runtime limit crosses IPC: it is applied to a running (here paused) job and
/// is what `list_jobs` reports back, so the inspector can show it (ADR-0015).
#[tokio::test]
async fn ipc_set_job_speed_limit_round_trip() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("speedlimit.bin")
        .size(4 * 1024 * 1024)
        .seed(44)
        .per_conn_rate(256 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("speed_limit", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = dir.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_ext(res.url(), Some(dest_str), None, true)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    // Setting it while the job is paused: it takes effect when the job starts.
    conn.set_job_speed_limit(&job_id, 512 * 1024).await.unwrap();
    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs.iter().find(|j| j.id == job_id).unwrap();
    assert_eq!(
        job.speed_limit,
        Some(512 * 1024),
        "the limit is reported back to the UI in bytes per second"
    );

    // 0 is how the UI clears it.
    conn.set_job_speed_limit(&job_id, 0).await.unwrap();
    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs.iter().find(|j| j.id == job_id).unwrap();
    assert_eq!(job.speed_limit, None, "0 clears the limit");

    let missing = conn.set_job_speed_limit("no-such-job", 1024).await;
    assert!(missing.is_err(), "an unknown job id must be an error");

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_handles_add_and_list_jobs() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("test.bin").size(1024 * 1024).seed(42).build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("add_list", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = dir.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_with_options(res.url(), Some(dest_str))
        .await
        .unwrap();
    assert!(!job_id.is_empty());

    // Give the engine a tick to register the job
    tokio::time::sleep(Duration::from_millis(50)).await;

    let jobs = conn.list_jobs().await.unwrap();
    assert!(jobs.iter().any(|j| j.id == job_id && j.url == res.url()));

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_add_job_keeps_the_origin_page_and_lists_it() {
    // The page a capture came from is stored with the job so "Refresh download address"
    // can reopen it instead of the direct CDN link.
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("origin.bin").size(1024 * 1024).seed(77).build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("origin_page", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = dir.path().to_string_lossy().into_owned();
    let page = "https://github.com/org/repo/releases/tag/v1";
    let resp = conn
        .send_request(Action::AddJob {
            url: res.url().to_string(),
            dest_dir: Some(dest_str),
            file_name: None,
            priority: None,
            headers: None,
            cookies: None,
            origin_page: Some(page.into()),
            checksum: None,
            paused: Some(true),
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
        .await
        .unwrap();
    let job_id = match resp.result {
        anchor_proto::ResponseResult::Ok {
            data: ResponseData::JobAdded { job_id, .. },
        } => job_id,
        other => panic!("unexpected response: {other:?}"),
    };

    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs.iter().find(|j| j.id == job_id).expect("job listed");
    assert_eq!(job.original_url, res.url());
    assert_eq!(job.origin_page.as_deref(), Some(page));
    // A job that never had one reports nothing rather than an empty string.
    assert!(job.referer.is_none() || job.referer.as_deref() != Some(""));

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_handles_pause_and_resume_lifecycle() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("lifecycle.bin")
        .size(4 * 1024 * 1024)
        .seed(43)
        .per_conn_rate(256 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("lifecycle", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = dir.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_with_options(res.url(), Some(dest_str))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Pause
    conn.pause_job(&job_id).await.unwrap();
    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs.iter().find(|j| j.id == job_id).unwrap();
    assert_eq!(job.state, "Paused");

    // Resume
    conn.resume_job(&job_id).await.unwrap();
    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs.iter().find(|j| j.id == job_id).unwrap();
    assert!(matches!(
        job.state.as_str(),
        "Downloading" | "Queued" | "Probing"
    ));

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_handles_cancel_job() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("cancel.bin")
        .size(4 * 1024 * 1024)
        .seed(44)
        .per_conn_rate(256 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("cancel", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = dir.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_with_options(res.url(), Some(dest_str))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;

    conn.cancel_job(&job_id).await.unwrap();
    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs.iter().find(|j| j.id == job_id).unwrap();
    assert_eq!(job.state, "Cancelled");

    handle.stop().await.unwrap();
}

// Exercises IPC command routing and host execution for `refresh_job`.
// The full validation chain (size probe, content sampling, validator check,
// and reject-if-different) is covered end-to-end by the M4 test suite (`tests/m4_refresh.rs`).
#[tokio::test]
async fn ipc_server_handles_refresh_job() {
    let srv = ChaosServer::start().await.unwrap();
    let res1 = srv
        .file("ref1.bin")
        .size(4 * 1024 * 1024)
        .seed(45)
        .per_conn_rate(256 * 1024)
        .build();
    let res2 = srv
        .file("ref2.bin")
        .size(4 * 1024 * 1024)
        .seed(45)
        .per_conn_rate(256 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("refresh", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = dir.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_with_options(res1.url(), Some(dest_str))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    conn.pause_job(&job_id).await.unwrap();
    conn.refresh_job(&job_id, res2.url()).await.unwrap();

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_survives_client_disconnect_without_crashing() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("disconnect.bin")
        .size(2 * 1024 * 1024)
        .seed(46)
        .per_conn_rate(256 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("disconnect", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    // Client 1 connects, adds a job, and abruptly drops connection
    {
        let client1 = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
        let mut conn1 = client1.connect().await.unwrap();
        conn1.hello().await.unwrap();
        let dest_str = dir.path().to_string_lossy().into_owned();
        let _ = conn1
            .add_job_with_options(res.url(), Some(dest_str))
            .await
            .unwrap();
        // Drop conn1 immediately
    }

    tokio::time::sleep(Duration::from_millis(100)).await;

    // Client 2 connects to the same running host and queries status
    let client2 = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn2 = client2.connect().await.unwrap();
    conn2.hello().await.unwrap();
    let jobs = conn2.list_jobs().await.unwrap();
    assert_eq!(jobs.len(), 1);

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn single_instance_second_launch_detects_running_instance() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("single_instance", dir.path());

    // First instance starts as primary
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    // Second instance attempts launch with same configuration
    let status = Host::check_single_instance(&config).await.unwrap();
    assert_eq!(
        status,
        SingleInstanceStatus::Attached,
        "second launch must detect existing running primary instance"
    );

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_handles_add_job_ext_paused_and_custom_dest() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("custom.bin").size(1024 * 1024).seed(42).build();

    let dir = tempfile::tempdir().unwrap();
    let custom_dest = tempfile::tempdir().unwrap();
    let config = test_config("add_ext", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest_str = custom_dest.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_ext(
            res.url(),
            Some(dest_str.clone()),
            Some("renamed.bin".into()),
            true, // paused = true (Download Later)
        )
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(50)).await;

    let jobs = conn.list_jobs().await.unwrap();
    let job = jobs
        .iter()
        .find(|j| j.id == job_id)
        .expect("job must exist");

    assert_eq!(job.file_name, "renamed.bin");
    assert_eq!(
        job.state, "Paused",
        "job added with paused: true must be in Paused state"
    );
    assert_eq!(job.dest_dir, dest_str);

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_handles_prompt_queue_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("prompt_queue", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    // A window (the Qt client's identifier) must be attached: a handoff with none is refused
    // (ADR-0024), and this test is about the queue's lifecycle once a window is there.
    conn.hello_with_client_id("anchor-qt").await.unwrap();

    let prompt = anchor_proto::DownloadPrompt {
        id: "prompt-42".to_string(),
        url: "https://example.com/file.bin".to_string(),
        file_name: Some("file.bin".to_string()),
        dest_dir: Some("/test/dir".to_string()),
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
    };

    let prompt_id = conn.enqueue_prompt(prompt.clone()).await.unwrap();
    assert_eq!(prompt_id, "prompt-42");

    // Duplicate prompt returns existing prompt id
    let dup_id = conn.enqueue_prompt(prompt.clone()).await.unwrap();
    assert_eq!(dup_id, "prompt-42");

    // List prompts shows queued prompt
    let prompts = conn.list_prompts().await.unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].id, "prompt-42");

    // Pop prompt pops it from queue
    let popped = conn.pop_prompt().await.unwrap();
    assert_eq!(popped.as_ref().map(|p| p.id.as_str()), Some("prompt-42"));

    // Next pop is None
    let empty = conn.pop_prompt().await.unwrap();
    assert!(empty.is_none());

    handle.stop().await.unwrap();
}

/// Two parts of one archive arrive through the same front door. Each handoff resolved to its own
/// address, so they are two downloads, not a duplicate — the key is the resolved address
/// (ADR-0145). Only a handoff that resolved to the same address is merged.
#[tokio::test]
async fn ipc_prompts_are_keyed_on_the_resolved_address_not_the_front_door() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("prompt_front_door", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello_with_client_id("anchor-qt").await.unwrap();

    let prompt = |id: &str, final_url: Option<&str>| anchor_proto::DownloadPrompt {
        id: id.to_string(),
        url: "https://filehost.example.test/download".to_string(),
        file_name: Some(format!("{id}.part.rar")),
        dest_dir: None,
        headers: None,
        cookies: None,
        origin_page: None,
        final_url: final_url.map(str::to_string),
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
    };

    assert_eq!(
        conn.enqueue_prompt(prompt(
            "part-one",
            Some("https://edge01.example.test/f/part-one")
        ))
        .await
        .unwrap(),
        "part-one"
    );
    assert_eq!(
        conn.enqueue_prompt(prompt(
            "part-two",
            Some("https://edge01.example.test/f/part-two")
        ))
        .await
        .unwrap(),
        "part-two"
    );
    assert_eq!(conn.list_prompts().await.unwrap().len(), 2);

    // The same resolved address is the same download: the second offer answers with the queued
    // prompt instead of adding another.
    assert_eq!(
        conn.enqueue_prompt(prompt(
            "part-two-again",
            Some("https://edge01.example.test/f/part-two")
        ))
        .await
        .unwrap(),
        "part-two"
    );
    assert_eq!(conn.list_prompts().await.unwrap().len(), 2);

    handle.stop().await.unwrap();
}

/// A handoff with no window attached is refused with `no_app` (ADR-0024): the bridge starts the
/// app and tries again, and nothing is queued into a daemon that could never show it.
#[tokio::test]
async fn ipc_enqueue_prompt_without_a_window_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("prompt_no_window", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello_with_client_id("test-client").await.unwrap();

    let prompt = anchor_proto::DownloadPrompt {
        id: "prompt-refused".to_string(),
        url: "https://example.com/refused.bin".to_string(),
        file_name: None,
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
    };

    let refused = conn.enqueue_prompt(prompt.clone()).await;
    assert!(
        matches!(refused, Err(anchor_host::HostError::NoApp)),
        "expected the no-window refusal, got {refused:?}"
    );
    assert!(
        conn.list_prompts().await.unwrap().is_empty(),
        "a refused handoff may not leave a prompt behind"
    );

    // The very same request from a window client is accepted: the refusal is about the window.
    conn.hello_with_client_id("anchor-qt").await.unwrap();
    let prompt_id = conn.enqueue_prompt(prompt).await.unwrap();
    assert_eq!(prompt_id, "prompt-refused");

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn ipc_server_handles_probe_request() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("probe-test.bin")
        .size(5 * 1024 * 1024)
        .seed(44)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("probe_req", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello_with_client_id("test-client").await.unwrap();

    let result = conn.probe(res.url(), None, None).await.unwrap();
    assert_eq!(result.total_len, Some(5 * 1024 * 1024));
    assert!(result.ranges_honoured);
    assert_eq!(result.file_name, "probe-test.bin");
    assert!(result.error.is_none());

    // Invalid URL returns error in result dto without breaking connection
    let bad_result = conn.probe("not a valid url", None, None).await.unwrap();
    assert!(bad_result.error.is_some());

    handle.stop().await.unwrap();
}

// --------------------------------------------- step 7: `check_target` and the policies (ADR-0018)

/// AF3a through the wire: existence, size, the first free `(n)` name, and the volume's free
/// space — and proof that the check itself is read-only.
#[tokio::test]
async fn ipc_check_target_reports_existence_names_and_free_space() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("check_target", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest = tempfile::tempdir().unwrap();
    let dest_str = dest.path().to_string_lossy().into_owned();

    // Nothing there yet: no duplicate, no job of ours, and the free space is readable.
    let check = conn
        .check_target(Some(dest_str.clone()), "af.bin")
        .await
        .unwrap();
    assert!(!check.exists);
    assert_eq!(check.existing_size, None);
    assert_eq!(check.suggested_name, "af.bin");
    assert_eq!(check.resumable_job_id, None);
    assert_eq!(check.dest_dir, dest_str);
    assert!(
        check.free_space.is_some_and(|bytes| bytes > 0),
        "the preflight needs a real number here: {check:?}"
    );

    // Read-only: the check created nothing at all.
    assert_eq!(
        std::fs::read_dir(dest.path()).unwrap().count(),
        0,
        "check_target must not touch the destination"
    );

    // A file (and its numbered duplicate) already lives there.
    std::fs::write(dest.path().join("af.bin"), b"already here").unwrap();
    std::fs::write(dest.path().join("af_2.bin"), b"already here").unwrap();
    let check = conn.check_target(Some(dest_str), "af.bin").await.unwrap();
    assert!(check.exists);
    assert_eq!(check.existing_size, Some(b"already here".len() as u64));
    assert_eq!(
        check.suggested_name, "af_3.bin",
        "the dialog must offer the name the publisher would pick"
    );

    // A destination folder that does not exist yet still reports its volume: the Add dialog
    // happily points at a folder the first byte will create.
    let missing = dest.path().join("not-created-yet");
    let check = conn
        .check_target(Some(missing.to_string_lossy().into_owned()), "af.bin")
        .await
        .unwrap();
    assert!(!check.exists);
    assert_eq!(check.suggested_name, "af.bin");
    assert!(check.free_space.is_some());

    handle.stop().await.unwrap();
}

/// AF3e through the wire: the check names the job that owns the target, which is what lets the
/// dialog offer to continue it instead of starting a duplicate.
#[tokio::test]
async fn ipc_check_target_names_the_job_that_owns_the_target() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("owned.bin")
        .size(4 * 1024 * 1024)
        .seed(9)
        .per_conn_rate(256 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("check_target_owner", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest = tempfile::tempdir().unwrap();
    let dest_str = dest.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_full(
            res.url(),
            Some(dest_str.clone()),
            Some("owned.bin".into()),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    conn.pause_job(&job_id).await.unwrap();

    let check = conn
        .check_target(Some(dest_str.clone()), "owned.bin")
        .await
        .unwrap();
    assert_eq!(
        check.resumable_job_id.as_deref(),
        Some(job_id.as_str()),
        "the paused job owns that name: {check:?}"
    );
    assert!(
        !check.exists,
        "the bytes are still in the part file, not at the final name"
    );
    assert_eq!(
        check.suggested_name, "owned_2.bin",
        "a numbered duplicate must skip the name this job reserved (ADR-0020): {check:?}"
    );

    // ADR-0097: the answer counts what the part file has not taken yet. The job is paused, so
    // the allocation the test reads is the one the host read.
    let part = dest.path().join(format!("{job_id}.anchor"));
    let allocated = fs4::FileExt::allocated_size(&std::fs::File::open(&part).unwrap()).unwrap();
    assert!(
        allocated < 4 * 1024 * 1024,
        "the part file must be sparse, not reserve the whole length: {allocated} bytes"
    );
    assert_eq!(
        check.resumable_remaining,
        Some(4 * 1024 * 1024 - allocated),
        "a resume must warn on total - allocated, not on the whole length: {check:?}"
    );
    let check = conn
        .check_target_for(Some(dest_str.clone()), "owned.bin", Some(job_id.clone()))
        .await
        .unwrap();
    assert_eq!(
        check.part_remaining,
        Some(4 * 1024 * 1024 - allocated),
        "the warning must compare free space with total - allocated: {check:?}"
    );

    // A name nobody owns is not offered for resume.
    let check = conn
        .check_target(Some(dest_str), "someone-else.bin")
        .await
        .unwrap();
    assert_eq!(check.resumable_job_id, None);

    handle.stop().await.unwrap();
}

/// AF3b through the wire: `exists_policy: "rename"` pins the checked name, so the dialog's
/// promise and the published name are the same string.
#[tokio::test]
async fn ipc_add_job_rename_policy_publishes_the_checked_name() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("rename-wire.bin")
        .size(1024 * 1024)
        .seed(12)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("rename_policy", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest = tempfile::tempdir().unwrap();
    let dest_str = dest.path().to_string_lossy().into_owned();
    std::fs::write(dest.path().join("rename-wire.bin"), b"occupied").unwrap();

    let check = conn
        .check_target(Some(dest_str.clone()), "rename-wire.bin")
        .await
        .unwrap();
    assert_eq!(check.suggested_name, "rename-wire_2.bin");

    let job_id = conn
        .add_job_with_policy(
            res.url(),
            Some(dest_str.clone()),
            Some(check.suggested_name.clone()),
            None,
            None,
            None,
            Some("rename".to_string()),
        )
        .await
        .unwrap();

    // Wait for it to finish, then check what was published.
    let mut state = String::new();
    for _ in 0..100 {
        let jobs = conn.list_jobs().await.unwrap();
        let job = jobs.iter().find(|j| j.id == job_id).unwrap();
        state = job.state.clone();
        if matches!(state.as_str(), "Completed" | "Failed") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state, "Completed");
    assert!(dest.path().join("rename-wire_2.bin").exists());
    assert_eq!(
        std::fs::read(dest.path().join("rename-wire.bin")).unwrap(),
        b"occupied",
        "the file that was already there is untouched"
    );

    handle.stop().await.unwrap();
}

/// AF3f through the wire: the policy governs, and a request with nothing to resume fails with a
/// readable reason instead of quietly starting over.
#[tokio::test]
async fn ipc_add_job_resume_with_nothing_to_resume_fails_readably() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("nothing.bin")
        .size(2 * 1024 * 1024)
        .seed(13)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("resume_nothing", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let dest = tempfile::tempdir().unwrap();
    std::fs::write(
        dest.path().join("nothing.bin"),
        b"a stranger's partial file",
    )
    .unwrap();
    let before: Vec<_> = std::fs::read_dir(dest.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();

    let err = conn
        .add_job_with_policy(
            res.url(),
            Some(dest.path().to_string_lossy().into_owned()),
            Some("nothing.bin".to_string()),
            None,
            None,
            None,
            Some("resume".to_string()),
        )
        .await
        .expect_err("nothing here can be resumed");
    let text = err.to_string();
    assert!(
        text.contains("no resumable data"),
        "the reason must reach the user: {text}"
    );

    let after: Vec<_> = std::fs::read_dir(dest.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        before.len(),
        after.len(),
        "nothing may be created or deleted"
    );
    assert!(
        conn.list_jobs().await.unwrap().is_empty(),
        "no job was added"
    );

    handle.stop().await.unwrap();
}

#[tokio::test]
async fn a_slow_request_does_not_starve_others_on_one_connection() {
    // P-21's second half. The host used to serve a connection strictly in order — read a line,
    // await the handler, write the reply — so one slow engine call delayed every later request on
    // the same connection: the window's poll, its settings write, its destination check. The
    // owner's logs have the shape of it (a Start Download answered after its dialog was gone,
    // `outcome 0 job`). Requests are served concurrently now, so the poll must be answered while
    // the slow one is still pending.
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("concurrent-serving", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    // An endpoint that accepts the probe and never answers: the probe waits on it (its own budget
    // ends it), which is what makes the concurrency visible without a sleep.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/file.bin", listener.local_addr().unwrap());

    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let probe = conn
        .send_without_waiting(Action::Probe {
            url,
            headers: None,
            cookies: None,
            post_data: None,
            post_content_type: None,
        })
        .await
        .unwrap();
    // The probe is genuinely in flight once its connection has landed.
    let (_stalled, _addr) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("the probe should have connected")
        .unwrap();

    let poll = conn.send_without_waiting(Action::ListJobs).await.unwrap();

    // Read until the poll is answered. A probe answer inside the window is the failure this test
    // exists for: it would mean the two were still served one after the other.
    let poll_came_first = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = conn.next_response().await.unwrap();
            if response.id == poll {
                return true;
            }
            if response.id == probe {
                return false;
            }
        }
    })
    .await
    .expect("list_jobs was not answered while the probe was still pending");
    assert!(
        poll_came_first,
        "list_jobs came back only after the probe: the connection is still served in order"
    );

    handle.stop().await.unwrap();
}

/// P-37 through the wire: the dialog's add is already transferring, and Start's `adopt_job`
/// moves it to the folder the user chose without asking the server again.
#[tokio::test]
async fn ipc_adopt_job_moves_the_dialog_time_download() {
    let srv = ChaosServer::start().await.unwrap();
    let size = 512 * KIB;
    let res = srv
        .file("adopt-wire.bin")
        .size(size)
        .seed(21)
        .per_conn_rate(128 * KIB)
        .build();
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("adopt", dir.path());
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();
    let client = anchor_host::HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello().await.unwrap();

    let first = tempfile::tempdir().unwrap();
    let chosen = tempfile::tempdir().unwrap();
    let facts = anchor_proto::ProbeResultDto {
        url: res.url().to_string(),
        final_url: res.url().to_string(),
        file_name: "adopt-wire.bin".into(),
        total_len: None,
        ranges_honoured: false,
        content_type: None,
        content_disposition: None,
        etag: None,
        last_modified: None,
        error: None,
    };
    let resp = conn
        .send_request(Action::AddJob {
            url: res.url().to_string(),
            dest_dir: Some(first.path().to_string_lossy().into_owned()),
            file_name: Some("adopt-wire.bin".into()),
            priority: None,
            headers: None,
            cookies: None,
            origin_page: None,
            checksum: None,
            paused: Some(false),
            exists_policy: None,
            facts: Some(Box::new(facts)),
            dialog_cap: None,
            segment_urls: None,
            segment_durations: None,
            post_data: None,
            post_content_type: None,
            prior_post_data: None,
            prior_post_content_type: None,
        })
        .await
        .unwrap();
    let job_id = match resp.result {
        anchor_proto::ResponseResult::Ok {
            data: ResponseData::JobAdded { job_id, job },
        } => {
            assert!(
                job.is_some(),
                "the add answers with the row the dialog shows"
            );
            job_id
        }
        other => panic!("unexpected response: {other:?}"),
    };

    let mut downloaded = 0;
    for _ in 0..100 {
        let jobs = conn.list_jobs().await.unwrap();
        downloaded = jobs
            .iter()
            .find(|j| j.id == job_id)
            .map(|j| j.downloaded)
            .unwrap_or(0);
        if downloaded > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(downloaded > 0, "the dialog-time add must be transferring");

    let resp = conn
        .send_request(Action::AdoptJob {
            job_id: job_id.clone(),
            dest_dir: chosen.path().to_string_lossy().into_owned(),
            file_name: "moved.bin".into(),
            checksum: None,
            paused: false,
        })
        .await
        .unwrap();
    assert!(
        matches!(resp.result, anchor_proto::ResponseResult::Ok { .. }),
        "{:?}",
        resp.result
    );

    let mut state = String::new();
    for _ in 0..200 {
        let jobs = conn.list_jobs().await.unwrap();
        let job = jobs.iter().find(|j| j.id == job_id).unwrap();
        state = job.state.clone();
        if matches!(state.as_str(), "Completed" | "Failed") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(state, "Completed");
    verify_file(&chosen.path().join("moved.bin"), 21, size).unwrap();
    assert!(
        first.path().read_dir().unwrap().next().is_none(),
        "the old folder must hold no part file"
    );

    handle.stop().await.unwrap();
}
