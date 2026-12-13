//! BUG-6 regression tests for `Engine::enqueue`.
//!
//! Chrome replays a burst of `downloads.onCreated` events at startup, and every event becomes
//! an `add_download`. Two things must hold: a stalled probe must not hold the caller forever
//! (each stuck shim keeps a browser process alive), and concurrent adds of one URL must share
//! one job instead of creating duplicates.
//!
//! WRITTEN BEFORE IMPLEMENTATION (AGENTS.md "tests first").

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anchor_core::{DownloadError, DownloadRequest};
use common::{TIMEOUT, engine};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};

/// Accepts every connection and never answers, so the probe's request waits for headers forever.
async fn spawn_blackhole() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held: Vec<TcpStream> = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    format!("http://{addr}/blackhole.bin")
}

/// A probe-only server. Each request is reported on `requests` and then held until `gate`
/// opens; the response is `416 bytes */0`, which the probe accepts as an empty file.
struct GatedServer {
    url: String,
    requests: mpsc::UnboundedReceiver<()>,
    gate: watch::Sender<bool>,
}

async fn read_request_head(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() > 16 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
        if stream.read(&mut byte).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.push(byte[0]);
    }
    Ok(())
}

async fn spawn_gated_server() -> GatedServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (req_tx, req_rx) = mpsc::unbounded_channel();
    let (gate_tx, gate_rx) = watch::channel(false);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let req_tx = req_tx.clone();
            let mut gate = gate_rx.clone();
            tokio::spawn(async move {
                if read_request_head(&mut stream).await.is_err() {
                    return;
                }
                let _ = req_tx.send(());
                let _ = gate.wait_for(|open| *open).await;
                let response = "HTTP/1.1 416 Range Not Satisfiable\r\n\
                    Content-Range: bytes */0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
    GatedServer {
        url: format!("http://{addr}/gated.bin"),
        requests: req_rx,
        gate: gate_tx,
    }
}

/// T2: a probe that never receives headers must end with a bounded, redacted network error.
/// The fixed code takes about 30 s (the probe budget), so the test deliberately runs that long.
#[tokio::test]
async fn probe_times_out_against_blackhole() {
    let url = spawn_blackhole().await;
    let dir = tempfile::tempdir().unwrap();
    let eng = engine(dir.path()).await;

    let started = tokio::time::Instant::now();
    let outcome = tokio::time::timeout(
        Duration::from_secs(40),
        eng.enqueue(DownloadRequest::new(url, dir.path())),
    )
    .await;

    let result = outcome.expect("enqueue must return within 40 s when the probe stalls");
    let err = result.expect_err("a stalled probe must not produce a job");
    assert!(
        matches!(&err, DownloadError::Network(msg) if msg.contains("timed out")),
        "expected a timed-out network error, got {err:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(35),
        "probe budget exceeded: {:?}",
        started.elapsed()
    );
}

/// T3: two adds of one URL that overlap in time must yield one job. The second add must
/// share the first add's result and must not issue its own probe.
#[tokio::test]
async fn concurrent_duplicate_add_creates_at_most_one_job() {
    let mut server = spawn_gated_server().await;
    let dir = tempfile::tempdir().unwrap();
    let eng = engine(dir.path()).await;

    let eng_a = eng.clone();
    let req_a = DownloadRequest::new(server.url.clone(), dir.path());
    let add_a = tokio::spawn(async move { eng_a.enqueue(req_a).await });

    // The first probe is in flight and blocked on the gate.
    tokio::time::timeout(TIMEOUT, server.requests.recv())
        .await
        .expect("first probe must reach the server")
        .expect("server must stay up");

    let eng_b = eng.clone();
    let req_b = DownloadRequest::new(server.url.clone(), dir.path());
    let add_b = tokio::spawn(async move { eng_b.enqueue(req_b).await });

    // Bounded negative check, not a synchronization sleep: the gate holds the first probe in
    // flight for the whole window, so a second probe reaching the server would be a duplicate.
    if let Ok(Some(())) = tokio::time::timeout(Duration::from_secs(2), server.requests.recv()).await
    {
        panic!("duplicate probe reached server while the first add was in flight");
    }

    let _ = server.gate.send(true);

    let job_a = tokio::time::timeout(TIMEOUT, add_a)
        .await
        .expect("first add must finish")
        .expect("first add task must not panic")
        .expect("first add must succeed");
    let job_b = tokio::time::timeout(TIMEOUT, add_b)
        .await
        .expect("second add must finish")
        .expect("second add task must not panic")
        .expect("second add must succeed");

    assert_eq!(
        job_a.id(),
        job_b.id(),
        "concurrent adds of one URL must share one job"
    );
    let jobs = eng.snapshot().await.unwrap();
    assert_eq!(
        jobs.len(),
        1,
        "expected exactly one job, found {}",
        jobs.len()
    );
}

/// Like `spawn_blackhole`, but counts accepted connections, so a test can tell how many probes
/// actually reached the server.
async fn spawn_counting_blackhole() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = accepted.clone();
    tokio::spawn(async move {
        let mut held: Vec<TcpStream> = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            held.push(stream);
        }
    });
    (format!("http://{addr}/storm.bin"), accepted)
}

/// BUG-6 round 2: a storm of adds for one stalled URL must not wedge the daemon. While ~200
/// followers wait on one 30 s probe, fresh adds for an unrelated fast URL must keep completing,
/// the storm must resolve within the probe budget, and only one probe may reach the server.
#[tokio::test]
async fn daemon_stays_responsive_under_enqueue_storm() {
    let (blackhole, probes_seen) = spawn_counting_blackhole().await;
    let fast = spawn_gated_server().await;
    let _ = fast.gate.send(true);
    let dir = tempfile::tempdir().unwrap();
    let eng = engine(dir.path()).await;

    let storm: Vec<_> = (0..200)
        .map(|_| {
            let eng = eng.clone();
            let req = DownloadRequest::new(blackhole.clone(), dir.path());
            tokio::spawn(async move { eng.enqueue(req).await })
        })
        .collect();

    // Liveness: one fresh add every 200 ms for 10 s, while the storm's leader is still probing.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut n = 0u32;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(200)).await;
        n += 1;
        let req = DownloadRequest::new(format!("{}?live={n}", fast.url), dir.path());
        let outcome = tokio::time::timeout(Duration::from_secs(2), eng.enqueue(req)).await;
        assert!(
            matches!(outcome, Ok(Ok(_))),
            "liveness add {n} did not complete within 2 s during the enqueue storm: {outcome:?}"
        );
    }

    let started = tokio::time::Instant::now();
    for handle in storm {
        let result = tokio::time::timeout(Duration::from_secs(35), handle)
            .await
            .expect("every storm add must resolve within 35 s")
            .expect("storm add task must not panic");
        assert!(
            matches!(&result, Err(DownloadError::Network(msg)) if msg.contains("timed out")),
            "storm add must share the stalled probe's outcome, got {result:?}"
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(35),
        "storm took too long to resolve after liveness window: {:?}",
        started.elapsed()
    );
    assert_eq!(
        probes_seen.load(Ordering::SeqCst),
        1,
        "200 adds of one URL must issue exactly one probe"
    );
}
