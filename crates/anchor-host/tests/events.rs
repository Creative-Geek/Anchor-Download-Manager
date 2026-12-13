//! Integration tests for the change feed (`subscribe`, docs/protocol.md 2.15).
//!
//! What the feed promises, and what these prove: subscribed connections get a first frame at
//! once and a frame per real change; frames keep arriving while a job can still move (so a
//! stalled download can reach `0 B/s` on screen); a paused world is silent; prompts are nudged,
//! not delivered; and connections that never subscribed see the request/reply stream they
//! always saw.

use std::time::Duration;

use anchor_core::EngineConfig;
use anchor_host::{ConnectedClient, Host, HostClient, HostConfig, ServerMessage};
use anchor_proto::{Action, DownloadPrompt, Event, EventKind};
use anchor_testkit::ChaosServer;

fn test_ipc_address(test_name: &str) -> String {
    #[cfg(windows)]
    {
        format!(
            r"\\.\pipe\anchor-test-events-{}-{}",
            test_name,
            std::process::id()
        )
    }
    #[cfg(unix)]
    {
        let dir = std::env::temp_dir();
        dir.join(format!(
            "anchor-test-events-{}-{}.sock",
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
        auth_token: "test-auth-events-secret".into(),
        data_dir: data_dir.to_path_buf(),
        engine_config: EngineConfig::default(),
    }
}

/// The next event within `budget`, skipping whatever replies are interleaved. `None` means
/// nothing arrived: either the budget ran out (silence — what the quiet tests assert) or the
/// connection ended.
async fn next_event(conn: &mut ConnectedClient, budget: Duration) -> Option<Event> {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, conn.next_message()).await {
            Ok(Ok(ServerMessage::Event(event))) => return Some(event),
            Ok(Ok(ServerMessage::Response(_))) => continue,
            Ok(Err(_)) | Err(_) => return None,
        }
    }
}

/// Waits for a frame whose first job matches `pred`; the feed can put a transitional state
/// (`Pausing`, say) in an earlier frame, and tests want the settled one.
async fn next_jobs_frame(
    conn: &mut ConnectedClient,
    budget: Duration,
    pred: impl Fn(&anchor_proto::JobSummaryDto) -> bool,
) -> Option<Vec<anchor_proto::JobSummaryDto>> {
    let deadline = tokio::time::Instant::now() + budget;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        match next_event(conn, left).await? {
            Event {
                kind: EventKind::JobsChanged { jobs },
                ..
            } if jobs.first().is_some_and(&pred) => return Some(jobs),
            _ => continue,
        }
    }
}

/// The first frame arrives without anyone asking, and every real change becomes one.
#[tokio::test]
async fn a_subscriber_gets_a_first_frame_and_a_frame_per_change() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("frame.bin").size(1024 * 1024).seed(21).build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("first_frame", dir.path());
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello_with_client_id("anchor-qt").await.unwrap();
    conn.subscribe().await.unwrap();

    // First frame: the world as it is, with nothing in it.
    let event = next_event(&mut conn, Duration::from_secs(2))
        .await
        .expect("a subscriber hears the first frame without asking");
    match event.kind {
        EventKind::JobsChanged { jobs } => assert!(jobs.is_empty(), "nothing is downloaded yet"),
        other => panic!("expected the first jobs frame, got {other:?}"),
    }

    // A paused add is a change: it pokes the feed, so a frame follows the reply.
    let dest = tempfile::tempdir().unwrap();
    let dest_str = dest.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_ext(res.url(), Some(dest_str), Some("frame.bin".into()), true)
        .await
        .unwrap();
    let jobs = next_jobs_frame(&mut conn, Duration::from_secs(2), |job| job.id == job_id)
        .await
        .expect("a new job is a frame");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].state, "Paused");

    // Nothing can move in a paused world: the feed is silent now.
    assert!(
        next_event(&mut conn, Duration::from_millis(800))
            .await
            .is_none(),
        "a paused job keeps no tick alive"
    );

    // A removal is a change too. Send from a separate control connection so `conn`'s synchronous
    // `send_request` helper cannot discard an interleaved `JobsChanged` frame while awaiting the
    // reply.
    let mut ctrl = client.connect().await.unwrap();
    ctrl.hello().await.unwrap();
    ctrl.remove_job(&job_id, true).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(left > Duration::ZERO, "the removal never reached the feed");
        if let Some(Event {
            kind: EventKind::JobsChanged { jobs },
            ..
        }) = next_event(&mut conn, left).await
        {
            if jobs.is_empty() {
                break;
            }
        }
    }

    handle.stop().await.unwrap();
    assert!(
        std::fs::read_dir(dest.path()).unwrap().next().is_none(),
        "removed job left files in dest"
    );
    dest.close().unwrap();
}

/// A job that can still move keeps the frames coming by itself — that is the clock behind the
/// client's "stall, then zero" rule — and pausing it stops the clock.
#[tokio::test]
async fn progress_paces_the_frames_and_the_100ms_ceiling_caps_them() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv
        .file("busy.bin")
        .size(64 * 1024 * 1024)
        .seed(22)
        .per_conn_rate(4 * 1024 * 1024)
        .build();

    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config("ticks", dir.path());
    // One connection at a steady rate, so the transfer outlives the sampling window whether or
    // not the machine is loaded; the ceiling, not the bandwidth, is what this test measures.
    config.engine_config.max_conns = 1;
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    conn.hello_with_client_id("anchor-qt").await.unwrap();
    conn.subscribe().await.unwrap();

    let dest = tempfile::tempdir().unwrap();
    let dest_str = dest.path().to_string_lossy().into_owned();
    let job_id = conn
        .add_job_ext(res.url(), Some(dest_str), Some("busy.bin".into()), false)
        .await
        .unwrap();

    // Collect for a fixed window without asking for anything, counting only frames that carry
    // new bytes. The 300 ms liveness tick alone repeats the same figure (~13 frames in 4 s); a
    // progress-paced feed hits the 100 ms ceiling instead, so there are far more (ADR-0032).
    let mut seen: Vec<u64> = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if let Some(Event {
            kind: EventKind::JobsChanged { jobs },
            ..
        }) = next_event(&mut conn, left).await
        {
            if let Some(job) = jobs.iter().find(|job| job.id == job_id) {
                if seen.last() != Some(&job.downloaded) {
                    seen.push(job.downloaded);
                }
            }
        }
    }
    assert!(
        seen.len() >= 20,
        "progress paces the frames, not the tick; got {} progress frames in 4 s",
        seen.len()
    );
    assert!(
        seen.last().unwrap() > seen.first().unwrap(),
        "the frames carry progress: {seen:?}"
    );
    // The ceiling bounds how many progress frames a fixed window can carry: one per 100 ms, plus
    // the two ends. Transport jitter only delays an arrival, never adds one, so the count is the
    // stable thing to check (the rule itself is pinned on an explicit clock in feed.rs).
    let window = Duration::from_secs(4);
    let ceiling = window.as_millis() as usize / 100 + 2;
    assert!(
        seen.len() <= ceiling,
        "the 100 ms feed ceiling holds: at most {ceiling} frames in {window:?}; got {}",
        seen.len()
    );

    // Pause: one last settled frame, then the world cannot move and the feed is silent.
    conn.pause_job(&job_id).await.unwrap();
    let jobs = next_jobs_frame(&mut conn, Duration::from_secs(3), |job| {
        job.id == job_id && job.state == "Paused"
    })
    .await
    .expect("the pause is a frame");
    assert_eq!(jobs[0].state, "Paused");
    assert!(
        next_event(&mut conn, Duration::from_millis(900))
            .await
            .is_none(),
        "a paused download does not keep the tick alive"
    );

    let mut ctrl = client.connect().await.unwrap();
    ctrl.hello().await.unwrap();
    ctrl.remove_job(&job_id, true).await.unwrap();
    handle.stop().await.unwrap();
    assert!(
        std::fs::read_dir(dest.path()).unwrap().next().is_none(),
        "removed job left files in dest"
    );
    dest.close().unwrap();
}

/// Prompts are announced to subscribers as a nudge; the prompt itself is still pulled, so
/// cookies never ride a frame. A second waiting prompt is announced again after the first pop.
#[tokio::test]
async fn a_waiting_prompt_is_announced_and_re_announced() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("prompts", dir.path());
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    let mut conn = client.connect().await.unwrap();
    // The window marker: prompts are refused while no window is attached (ADR-0024).
    conn.hello_with_client_id("anchor-qt").await.unwrap();
    conn.subscribe().await.unwrap();

    let prompt = |id: &str, url: &str| DownloadPrompt {
        id: id.into(),
        url: url.into(),
        file_name: Some("prompt.bin".into()),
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

    conn.enqueue_prompt(prompt("p1", "https://example.com/one.bin"))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(left > Duration::ZERO, "the prompt was never announced");
        if let Some(Event {
            kind: EventKind::PromptAvailable,
            ..
        }) = next_event(&mut conn, left).await
        {
            break;
        }
    }

    // The client pulls the prompt; the nudge carried no cookies because it carried nothing.
    let popped = conn
        .pop_prompt()
        .await
        .unwrap()
        .expect("the prompt is waiting");
    assert_eq!(popped.id, "p1");
    assert!(popped.cookies.is_none());

    // A second prompt is a second announcement.
    conn.enqueue_prompt(prompt("p2", "https://example.com/two.bin"))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            left > Duration::ZERO,
            "the second prompt was never announced"
        );
        if let Some(Event {
            kind: EventKind::PromptAvailable,
            ..
        }) = next_event(&mut conn, left).await
        {
            break;
        }
    }

    handle.stop().await.unwrap();
}

/// Subscribing is per connection and opt-in: a client that never asks sees exactly the
/// request/reply stream it always did (the bridge and the CLI must stay untouched).
#[tokio::test]
async fn connections_that_did_not_subscribe_see_no_frames() {
    let srv = ChaosServer::start().await.unwrap();
    let res = srv.file("quiet.bin").size(512 * 1024).seed(23).build();

    let dir = tempfile::tempdir().unwrap();
    let config = test_config("opt_in", dir.path());
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    let mut plain = client.connect().await.unwrap();
    plain.hello_with_client_id("anchor-cli").await.unwrap();

    let mut subscriber = client.connect().await.unwrap();
    subscriber.hello_with_client_id("anchor-qt").await.unwrap();
    subscriber.subscribe().await.unwrap();
    let _first = next_event(&mut subscriber, Duration::from_secs(2))
        .await
        .expect("the subscriber heard something");

    // A change that the subscriber hears about...
    let dest = tempfile::tempdir().unwrap();
    let dest_str = dest.path().to_string_lossy().into_owned();
    let job_id = plain
        .add_job_ext(res.url(), Some(dest_str), Some("quiet.bin".into()), true)
        .await
        .unwrap();
    let _frame = next_jobs_frame(&mut subscriber, Duration::from_secs(2), |job| {
        job.id == job_id
    })
    .await
    .expect("the change reached the subscriber");

    // ...must not reach the connection that never subscribed.
    assert!(
        tokio::time::timeout(Duration::from_millis(600), plain.next_message())
            .await
            .is_err(),
        "an unsubscribed connection sees no unsolicited lines"
    );

    plain.remove_job(&job_id, true).await.unwrap();
    handle.stop().await.unwrap();
    assert!(
        std::fs::read_dir(dest.path()).unwrap().next().is_none(),
        "removed job left files in dest"
    );
    dest.close().unwrap();
}

/// The handshake gates the feed like everything else: an unauthenticated connection cannot
/// subscribe and hears nothing.
#[tokio::test]
async fn subscribe_requires_the_handshake() {
    let dir = tempfile::tempdir().unwrap();
    let config = test_config("auth", dir.path());
    let host = Host::new(config.clone());
    let handle = host.start().await.unwrap();

    let client = HostClient::new(&config.ipc_address, &config.auth_token);
    let mut anon = client.connect().await.unwrap();
    let response = anon.send_request(Action::Subscribe).await.unwrap();
    assert!(
        matches!(response.result, anchor_proto::ResponseResult::Error { .. }),
        "subscribe must be refused without hello"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(500), anon.next_message())
            .await
            .is_err(),
        "a refused subscribe hears nothing"
    );

    anon.hello().await.unwrap();
    anon.subscribe().await.unwrap();
    let _ = next_event(&mut anon, Duration::from_secs(2))
        .await
        .expect("after the handshake the feed is open");

    handle.stop().await.unwrap();
}
