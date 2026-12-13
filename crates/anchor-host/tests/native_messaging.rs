//! Integration tests for Native Messaging bridge (`anchor-host --nm-host`).
//!
//! Follows ADR-0012 and docs/protocol.md Section 3.

use anchor_core::EngineConfig;
use anchor_host::{
    AppLauncher, BridgeOptions, ConnectedClient, Host, HostClient, HostConfig, run_nm_bridge,
    run_nm_bridge_with,
};
use anchor_proto::Action;
use anchor_testkit::ChaosServer;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn test_ipc_address(test_name: &str) -> String {
    #[cfg(windows)]
    {
        format!(
            r"\\.\pipe\anchor-test-nm-{}-{}",
            test_name,
            std::process::id()
        )
    }
    #[cfg(unix)]
    {
        let dir = std::env::temp_dir();
        dir.join(format!(
            "anchor-test-nm-{}-{}.sock",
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
        auth_token: "test-auth-nm-secret".into(),
        data_dir: data_dir.to_path_buf(),
        engine_config: EngineConfig::default(),
    }
}

#[tokio::test]
async fn nm_handshake_hello() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("hello", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    let req = json!({
        "v": 1,
        "id": "nm-1",
        "type": "hello",
        "ext_version": "0.1.0"
    });
    anchor_proto::write_nm_message(&mut client_write, &req)
        .await
        .unwrap();

    let resp: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();

    assert_eq!(resp["v"], 1);
    assert_eq!(resp["id"], "nm-1");
    assert_eq!(resp["type"], "hello");
    assert!(resp["host_version"].is_string());

    drop(client_read);
    drop(client_write);
    let _ = bridge_handle.await;
    handle.stop().await.unwrap();
}

#[tokio::test]
async fn nm_add_download_accepted_gate_i6() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("nm-test.iso").size(1024 * 1024).seed(77).build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("add", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    // The window the handoff is shown in must be attached before the bridge queues anything
    // (ADR-0024), and it must take the prompt: the bridge now holds its answer until the GUI does
    // (ADR-0116), so a client that only connects would make the handoff time out.
    let mut window = attach_client(&config, "anchor-qt").await;
    let pop_task = tokio::spawn(async move {
        loop {
            match window.pop_prompt().await {
                Ok(Some(_)) => {}
                Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(_) => break,
            }
        }
    });

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    let add_req = json!({
        "v": 1,
        "id": "add-1",
        "type": "add_download",
        "url": res.url(),
        "filename": "nm-test.iso",
        "size": 1024 * 1024,
        "origin": "downloads_api"
    });
    anchor_proto::write_nm_message(&mut client_write, &add_req)
        .await
        .unwrap();

    let resp: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();

    // Invariant I6: response must be "accepted" before extension cancels browser download
    assert_eq!(resp["v"], 1);
    assert_eq!(resp["id"], "add-1");
    assert_eq!(resp["type"], "accepted");
    assert_eq!(resp["action"], "new");
    assert!(resp["job_id"].is_string());

    drop(client_read);
    drop(client_write);
    let _ = bridge_handle.await;
    pop_task.abort();
    handle.stop().await.unwrap();
}

#[tokio::test]
async fn nm_second_handoff_after_a_taken_prompt_is_new() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("nm-dup.iso").size(1024 * 1024).seed(78).build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("dup", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    // A window must be attached and must take the prompt (ADR-0116); a prompt that is only queued
    // makes the bridge wait, then reject.
    let mut window = attach_client(&config, "anchor-qt").await;
    let pop_task = tokio::spawn(async move {
        loop {
            match window.pop_prompt().await {
                Ok(Some(_)) => {}
                Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(_) => break,
            }
        }
    });

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    let add_req1 = json!({
        "v": 1,
        "id": "dup-1",
        "type": "add_download",
        "url": res.url(),
        "filename": "nm-dup.iso"
    });
    anchor_proto::write_nm_message(&mut client_write, &add_req1)
        .await
        .unwrap();
    let resp1: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();
    assert_eq!(resp1["type"], "accepted");

    // Add again with different request id
    let add_req2 = json!({
        "v": 1,
        "id": "dup-2",
        "type": "add_download",
        "url": res.url(),
        "filename": "nm-dup.iso"
    });
    anchor_proto::write_nm_message(&mut client_write, &add_req2)
        .await
        .unwrap();
    let resp2: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();
    // The first prompt was taken, so this is a fresh handoff, not a duplicate prompt. The
    // duplicate branch still covers two bridges looking at the same queued prompt.
    assert_eq!(resp2["id"], "dup-2");
    assert_eq!(resp2["type"], "accepted");
    assert_eq!(resp2["action"], "new");

    drop(client_read);
    drop(client_write);
    let _ = bridge_handle.await;
    pop_task.abort();
    handle.stop().await.unwrap();
}

/// A handoff no window takes must not cancel the browser download: the bridge removes the queued
/// prompt and answers `rejected` at the take bound (ADR-0116, the Firefox WIP failure).
#[tokio::test]
async fn a_prompt_no_window_takes_is_removed_and_the_browser_keeps_the_download() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("handoff-untaken", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    // Attached as the window, but deliberately never calls pop_prompt.
    let mut window = attach_client(&config, "anchor-qt").await;

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);
    let bridge_cfg = config.clone();
    let bridge_handle = tokio::spawn(async move {
        run_nm_bridge_with(
            server_read,
            server_write,
            &bridge_cfg,
            &TestLauncher {
                calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
                action: Box::new(|_cfg: &HostConfig| false),
            },
            BridgeOptions {
                app_start_timeout: Duration::from_secs(2),
                handoff_take_timeout: Duration::from_millis(150),
            },
        )
        .await
    });

    let started = Instant::now();
    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "untaken-1",
        "https://example.com/untaken.bin",
    )
    .await;
    assert_eq!(resp["type"], "rejected", "answer was: {resp}");
    assert_eq!(resp["reason"], "app_busy");
    assert!(
        started.elapsed() >= Duration::from_millis(100),
        "the take bound must be observed, took {:?}",
        started.elapsed()
    );
    assert!(
        window.list_prompts().await.unwrap().is_empty(),
        "the untaken prompt must be removed"
    );

    drop(client_write);
    drop(client_read);
    let _ = bridge_handle.await;
    handle.stop().await.unwrap();
}

#[tokio::test]
async fn nm_framing_limits_and_malformed_json() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("malformed", dir.path());

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    // Write invalid JSON with valid 4-byte length header
    let invalid_payload = b"not-valid-json{";
    use tokio::io::AsyncWriteExt;
    client_write
        .write_u32_le(invalid_payload.len() as u32)
        .await
        .unwrap();
    client_write.write_all(invalid_payload).await.unwrap();
    client_write.flush().await.unwrap();

    let resp: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();
    assert_eq!(resp["type"], "rejected");
    assert_eq!(resp["reason"], "malformed_json");

    drop(client_read);
    drop(client_write);
    let _ = bridge_handle.await;
}

#[tokio::test]
async fn nm_daemon_unavailable_rejection() {
    let dir = tempfile::tempdir().unwrap();
    // Non-existent daemon pipe with no host running. The bridge tries to start the app, finds no
    // sibling `anchor` executable next to the test binary, and answers at once — the bound is for
    // an app that really starts, not for a launch that cannot.
    let config = test_config("offline", dir.path());

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    let add_req = json!({
        "v": 1,
        "id": "off-1",
        "type": "add_download",
        "url": "https://example.com/file.zip"
    });
    anchor_proto::write_nm_message(&mut client_write, &add_req)
        .await
        .unwrap();

    let resp: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();
    assert_eq!(resp["type"], "rejected");
    assert_eq!(resp["reason"], "app_unavailable");

    drop(client_read);
    drop(client_write);
    let _ = bridge_handle.await;
}

#[tokio::test]
async fn nm_one_shot_chrome_pattern_close_stdin_before_reading_response() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("oneshot", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let (mut client_write, server_read) = tokio::io::duplex(4096);
    let (server_write, mut client_read) = tokio::io::duplex(4096);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    let req = json!({
        "v": 1,
        "id": "nm-oneshot-1",
        "type": "hello",
        "ext_version": "0.1.0"
    });
    anchor_proto::write_nm_message(&mut client_write, &req)
        .await
        .unwrap();

    // Chrome's one-shot pattern: close stdin immediately after writing request
    drop(client_write);

    // Host must still deliver framed response on stdout despite stdin being closed
    let resp: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();

    assert_eq!(resp["v"], 1);
    assert_eq!(resp["id"], "nm-oneshot-1");
    assert_eq!(resp["type"], "hello");
    assert!(resp["host_version"].is_string());

    let bridge_res = bridge_handle.await.unwrap();
    assert!(
        bridge_res.is_ok(),
        "bridge should exit cleanly on EOF: {bridge_res:?}"
    );
    handle.stop().await.unwrap();
}

#[tokio::test]
async fn nm_cli_flag_chrome_extension_origin_launches_nm_bridge() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("cli_origin", dir.path());
    std::fs::write(dir.path().join("auth_token"), &config.auth_token).unwrap();

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let exe = env!("CARGO_BIN_EXE_anchor-host");
    let mut child = tokio::process::Command::new(exe)
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--ipc")
        .arg(&config.ipc_address)
        .arg("chrome-extension://nnjfbcoggopecnmegalcbomeaoahcfag/")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("must spawn anchor-host with chrome-extension origin");

    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let req = json!({
        "v": 1,
        "id": "nm-cli-1",
        "type": "hello",
        "ext_version": "0.1.0"
    });
    anchor_proto::write_nm_message(&mut stdin, &req)
        .await
        .unwrap();
    drop(stdin); // Close stdin (Chrome one-shot)

    // Child must produce framed NM response on stdout, NOT plain-text attached message
    let resp: Value = anchor_proto::read_nm_message(&mut stdout).await.expect(
        "must read framed NM response from anchor-host launched with chrome-extension origin",
    );

    assert_eq!(resp["v"], 1);
    assert_eq!(resp["id"], "nm-cli-1");
    assert_eq!(resp["type"], "hello");

    let status = child.wait().await.unwrap();
    assert!(status.success(), "child should exit with 0, got {status}");

    handle.stop().await.unwrap();
}

/// BUG-6: Chrome keeps a one-shot host process alive until it exits, and a browser that has
/// its stdin pipe open keeps the bridge reading. Once the reply is written the shim must
/// exit on its own, otherwise a burst of downloads leaves one idle process per event.
#[tokio::test]
async fn nm_shim_exits_after_reply_with_stdin_open() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("shim-exit", dir.path());

    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let (mut client_write, server_read) = tokio::io::duplex(4096);
    let (server_write, mut client_read) = tokio::io::duplex(4096);

    let bridge_cfg = config.clone();
    let bridge_handle =
        tokio::spawn(async move { run_nm_bridge(server_read, server_write, &bridge_cfg).await });

    let req = json!({
        "v": 1,
        "id": "nm-open-1",
        "type": "hello",
        "ext_version": "0.1.0"
    });
    anchor_proto::write_nm_message(&mut client_write, &req)
        .await
        .unwrap();

    let resp: Value = anchor_proto::read_nm_message(&mut client_read)
        .await
        .unwrap();
    assert_eq!(resp["type"], "hello");

    // stdin stays open: client_write is still alive, so the bridge never sees EOF.
    let joined = tokio::time::timeout(std::time::Duration::from_secs(5), bridge_handle)
        .await
        .expect("bridge must exit within 5 s of replying, even with stdin still open (BUG-6)");
    joined
        .expect("bridge task must not panic")
        .expect("bridge must exit cleanly");

    drop(client_write);
    drop(client_read);
    handle.stop().await.unwrap();
}

/// BUG-6 round 2 (T5): a shim whose daemon is absent answers its one message and then exits,
/// even while Chrome keeps stdin open. Runs the real binary: `tokio::io::stdin()` reads on a
/// blocking thread that runtime shutdown cannot cancel, so the process exits only if the bridge
/// returns from `main` via `process::exit`. WRITTEN BEFORE IMPLEMENTATION (expected to fail).
#[tokio::test]
async fn shim_exits_after_reply_while_stdin_stays_open() {
    let dir = tempfile::tempdir().unwrap();
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_anchor-host"))
        .arg("--data-dir")
        .arg(dir.path())
        .arg("--ipc")
        .arg(test_ipc_address("shim-exit"))
        .arg("chrome-extension://test/")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();

    let hello = json!({
        "v": 1,
        "id": "t5-1",
        "type": "hello",
        "ext_version": "0.1.0"
    });
    anchor_proto::write_nm_message(&mut stdin, &hello)
        .await
        .unwrap();

    let resp: Value = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        anchor_proto::read_nm_message(&mut stdout),
    )
    .await
    .expect("shim must reply within 10 s")
    .unwrap();
    assert_eq!(resp["type"], "rejected");
    assert_eq!(resp["reason"], "app_unavailable");

    // stdin stays open (`stdin` is still alive): the process must exit on its own.
    let status = tokio::time::timeout(std::time::Duration::from_secs(10), child.wait())
        .await
        .expect("shim must exit within 10 s of replying, even with stdin still open (BUG-6)")
        .unwrap();
    assert!(status.success(), "shim exited with {status}");
    drop(stdin);
}

// ---------------------------------------------------------------------------------------------
// Starting the app (ADR-0024 decision 2). These drive `run_nm_bridge_with` with a launcher the
// test owns, so no test ever opens a real window: the launcher brings up a standalone daemon (the
// stand-in for the app, whose daemon is the same binary) and, where the test wants an
// `accepted`, a window client attached to it.
// ---------------------------------------------------------------------------------------------

/// A launcher a test drives: it counts calls and runs the test's action instead of starting a
/// window. The count is how "one launch per bridge process" is asserted.
struct TestLauncher {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    action: Box<dyn Fn(&HostConfig) -> bool + Send + Sync>,
}

impl AppLauncher for TestLauncher {
    fn launch(&self, config: &HostConfig) -> bool {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        (self.action)(config)
    }
}

/// The stand-in for the app: a standalone daemon on the handoff's own pipe and data dir.
///
/// A daemon must never outlive the test that started it: a live child holds the test's inherited
/// std handles, and cargo then waits forever for output the run will never end (the "test run
/// that never returns"). The guard kills it however the test ends, panic included.
struct DaemonGuard(std::process::Child);

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_standalone_daemon(config: &HostConfig) -> DaemonGuard {
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_anchor-host"))
        .arg("--data-dir")
        .arg(&config.data_dir)
        .arg("--ipc")
        .arg(&config.ipc_address)
        .arg("--standalone")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("the host binary must start");
    DaemonGuard(child)
}

/// The daemons a launcher started, owned by the test so they are killed when it ends.
type DaemonSlot = std::sync::Arc<std::sync::Mutex<Vec<DaemonGuard>>>;

/// Attaches to the daemon as a client of the given identity and stays connected.
async fn attach_client(config: &HostConfig, client_version: &str) -> ConnectedClient {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let client = HostClient::new(&config.ipc_address, &config.auth_token);
        if let Ok(mut conn) = client.connect().await {
            if conn.hello_with_client_id(client_version).await.is_ok() {
                return conn;
            }
        }
        assert!(Instant::now() < deadline, "the daemon must come up");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

/// Sends one `add_download` and reads the bridge's answer to it.
async fn add_download<W, R>(writer: &mut W, reader: &mut R, id: &str, url: &str) -> Value
where
    W: tokio::io::AsyncWrite + Unpin,
    R: tokio::io::AsyncRead + Unpin,
{
    let req = json!({
        "v": 1,
        "id": id,
        "type": "add_download",
        "url": url,
        "filename": "",
        "mime": "application/octet-stream",
        "cookies": "",
        "headers": {}
    });
    anchor_proto::write_nm_message(writer, &req).await.unwrap();
    anchor_proto::read_nm_message(reader).await.unwrap()
}

/// Stops a daemon the test started, over IPC, the way the app's Exit does.
async fn stop_daemon(config: &HostConfig) {
    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    if let Ok(mut conn) = client.connect().await {
        let _ = conn.hello_with_client_id("test-client").await;
        let _ = conn.send_request(Action::Shutdown).await;
    }
}

/// A handoff with nothing running starts the app, waits for its daemon, and — once a window
/// attaches — is accepted. A second handoff on the same bridge reuses the app: one launch.
#[tokio::test]
async fn a_handoff_starts_the_app_and_is_accepted_once_a_window_attaches() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("handoff-start", dir.path());
    std::fs::write(dir.path().join("auth_token"), &config.auth_token).unwrap();

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let daemons: DaemonSlot = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let launcher = TestLauncher {
        calls: calls.clone(),
        action: Box::new(move |cfg: &HostConfig| {
            let started = spawn_standalone_daemon(cfg);
            // The app's own connection: attaches as the window and stays for the test.
            let cfg = cfg.clone();
            tokio::spawn(async move {
                let mut window = attach_client(&cfg, "anchor-qt").await;
                loop {
                    match window.pop_prompt().await {
                        Ok(Some(_)) => {}
                        Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                        Err(_) => break,
                    }
                }
            });
            daemons.lock().unwrap().push(started);
            true
        }),
    };

    let (client_io, server_io) = tokio::io::duplex(65536);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);
    let bridge_cfg = config.clone();
    let bridge_handle = tokio::spawn(async move {
        run_nm_bridge_with(
            server_read,
            server_write,
            &bridge_cfg,
            &launcher,
            BridgeOptions {
                app_start_timeout: Duration::from_secs(10),
                ..BridgeOptions::default()
            },
        )
        .await
    });

    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "start-1",
        "https://example.com/started.bin",
    )
    .await;
    assert_eq!(resp["type"], "accepted", "answer was: {resp}");
    assert_eq!(resp["action"], "new");

    // A second handoff while the app is up: still exactly one launch.
    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "start-2",
        "https://example.com/second.bin",
    )
    .await;
    assert_eq!(resp["type"], "accepted", "answer was: {resp}");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a bridge process may start the app only once"
    );

    drop(client_write);
    drop(client_read);
    let _ = bridge_handle.await;
    stop_daemon(&config).await;
}

/// No app executable to start: the handoff is refused at once, not after the bound.
#[tokio::test]
async fn a_handoff_with_no_app_to_start_is_refused_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("handoff-no-app", dir.path());

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let launcher = TestLauncher {
        calls: calls.clone(),
        action: Box::new(|_cfg: &HostConfig| false),
    };

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);
    let bridge_cfg = config.clone();
    let bridge_handle = tokio::spawn(async move {
        run_nm_bridge_with(
            server_read,
            server_write,
            &bridge_cfg,
            &launcher,
            BridgeOptions {
                app_start_timeout: Duration::from_secs(20),
                ..BridgeOptions::default()
            },
        )
        .await
    });

    let started = Instant::now();
    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "no-app-1",
        "https://example.com/no-app.bin",
    )
    .await;
    assert_eq!(resp["type"], "rejected");
    assert_eq!(resp["reason"], "app_unavailable");
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "a launch that cannot happen answers at once, took {:?}",
        started.elapsed()
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    drop(client_write);
    drop(client_read);
    let _ = bridge_handle.await;
}

/// The app "starts" but never brings up a daemon: the handoff ends at the bound, with the browser
/// keeping the download, and the bridge does not try a second launch for the next message.
#[tokio::test]
async fn a_handoff_where_the_app_never_answers_respects_the_bound() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("handoff-silent", dir.path());

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let launcher = TestLauncher {
        calls: calls.clone(),
        action: Box::new(|_cfg: &HostConfig| true),
    };

    let (client_io, server_io) = tokio::io::duplex(4096);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);
    let bridge_cfg = config.clone();
    let bridge_handle = tokio::spawn(async move {
        run_nm_bridge_with(
            server_read,
            server_write,
            &bridge_cfg,
            &launcher,
            BridgeOptions {
                app_start_timeout: Duration::from_millis(300),
                ..BridgeOptions::default()
            },
        )
        .await
    });

    let started = Instant::now();
    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "silent-1",
        "https://example.com/silent.bin",
    )
    .await;
    assert_eq!(resp["type"], "rejected");
    assert_eq!(resp["reason"], "app_unavailable");
    assert!(
        started.elapsed() >= Duration::from_millis(300),
        "the bound must be waited out, took only {:?}",
        started.elapsed()
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "and the bound must actually bound, took {:?}",
        started.elapsed()
    );

    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "silent-2",
        "https://example.com/silent2.bin",
    )
    .await;
    assert_eq!(resp["reason"], "app_unavailable");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "the second message must not start another app"
    );

    drop(client_write);
    drop(client_read);
    let _ = bridge_handle.await;
}

/// A daemon is running but no window is attached (a standalone one, or the app still connecting):
/// queueing would cancel a browser download for a dialog nothing can show, so the handoff starts
/// the app, waits for its window, and is accepted once the window takes it.
#[tokio::test]
async fn a_handoff_with_a_daemon_but_no_window_starts_the_app_and_waits() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("handoff-no-window", dir.path());
    std::fs::write(dir.path().join("auth_token"), &config.auth_token).unwrap();

    // Already running: the daemon the bridge will find on its first connect. The control client
    // waits until it is actually listening, so the bridge's first connect succeeds with no window
    // attached — the state this test is about.
    let _daemon = spawn_standalone_daemon(&config);
    let _control = attach_client(&config, "test-client").await;

    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let launcher = TestLauncher {
        calls: calls.clone(),
        action: Box::new(|cfg: &HostConfig| {
            let cfg = cfg.clone();
            tokio::spawn(async move {
                let mut window = attach_client(&cfg, "anchor-qt").await;
                loop {
                    match window.pop_prompt().await {
                        Ok(Some(_)) => {}
                        Ok(None) => tokio::time::sleep(Duration::from_millis(10)).await,
                        Err(_) => break,
                    }
                }
            });
            true
        }),
    };

    let (client_io, server_io) = tokio::io::duplex(65536);
    let (mut client_read, mut client_write) = tokio::io::split(client_io);
    let (server_read, server_write) = tokio::io::split(server_io);
    let bridge_cfg = config.clone();
    let bridge_handle = tokio::spawn(async move {
        run_nm_bridge_with(
            server_read,
            server_write,
            &bridge_cfg,
            &launcher,
            BridgeOptions {
                app_start_timeout: Duration::from_secs(10),
                ..BridgeOptions::default()
            },
        )
        .await
    });

    let resp = add_download(
        &mut client_write,
        &mut client_read,
        "no-window-1",
        "https://example.com/waited.bin",
    )
    .await;
    assert_eq!(resp["type"], "accepted", "answer was: {resp}");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

    drop(client_write);
    drop(client_read);
    let _ = bridge_handle.await;
    stop_daemon(&config).await;
}
