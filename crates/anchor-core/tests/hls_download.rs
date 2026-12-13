//! HLS (`.m3u8` and sequential `.ts`) download integration tests.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anchor_core::{DownloadRequest, JobState};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

async fn read_http_head(stream: &mut TcpStream) -> (String, String, HashMap<String, String>) {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
        if head.len() > 32 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.split("\r\n");
    let req_line = lines.next().unwrap_or("");
    let mut parts = req_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    (method, path, headers)
}

async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
    send_body: bool,
) {
    let mut resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    let _ = stream.write_all(resp.as_bytes()).await;
    if send_body && !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.shutdown().await;
}

#[tokio::test]
async fn m3u8_master_picks_best_variant_and_concatenates_segments() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let requested_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let paths_log = requested_paths.clone();

    tokio::spawn(async move {
        let master_body = b"#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=500000,RESOLUTION=640x360\n\
            low/index.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2400000,RESOLUTION=1920x1080\n\
            high/index.m3u8\n";
        let high_body = b"#EXTM3U\n\
            #EXT-X-TARGETDURATION:6\n\
            #EXTINF:6.0,\n\
            seg-01.ts\n\
            #EXTINF:6.0,\n\
            seg-02.ts\n\
            #EXT-X-ENDLIST\n";

        while let Ok((mut stream, _)) = listener.accept().await {
            let paths = paths_log.clone();
            tokio::spawn(async move {
                let (method, path, _) = read_http_head(&mut stream).await;
                let send_body = method != "HEAD";
                if method == "GET" {
                    paths.lock().unwrap().push(path.clone());
                }
                match path.as_str() {
                    "/videos/master.m3u8" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "application/vnd.apple.mpegurl")],
                            master_body,
                            send_body,
                        )
                        .await;
                    }
                    "/videos/high/index.m3u8" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "application/vnd.apple.mpegurl")],
                            high_body,
                            send_body,
                        )
                        .await;
                    }
                    "/videos/high/seg-01.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            b"AAA-SEG1-",
                            send_body,
                        )
                        .await;
                    }
                    "/videos/high/seg-02.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            b"BBB-SEG2",
                            send_body,
                        )
                        .await;
                    }
                    _ => {
                        write_response(&mut stream, "404 Not Found", &[], b"not found", send_body)
                            .await;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let url = format!("http://{addr}/videos/master.m3u8");

    let job = eng
        .enqueue(DownloadRequest::new(&url, dir.path()).with_file_name("Lesson.mp4"))
        .await
        .unwrap();
    let done = job.join().await.unwrap();

    assert_eq!(done.file_name, "Lesson.mp4");
    let bytes = tokio::fs::read(&done.path).await.unwrap();
    assert_eq!(bytes, b"AAA-SEG1-BBB-SEG2");

    let paths = requested_paths.lock().unwrap().clone();
    assert!(
        !paths.iter().any(|p| p.contains("/low/")),
        "must select highest resolution/bandwidth variant, saw {paths:?}"
    );
}

#[tokio::test]
async fn sequential_ts_stream_starts_from_segment_01_rotates_cookies_and_stops_on_404() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let cookie_log: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cookie_log_srv = cookie_log.clone();

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let log = cookie_log_srv.clone();
            tokio::spawn(async move {
                let (method, path, headers) = read_http_head(&mut stream).await;
                let send_body = method != "HEAD";
                if method == "GET" {
                    log.lock().unwrap().push((
                        path.clone(),
                        headers.get("cookie").cloned().unwrap_or_default(),
                    ));
                }
                match path.as_str() {
                    "/gcs-media/videos/179/stream_0/segment-01.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[
                                ("Content-Type", "video/mp2t"),
                                ("Set-Cookie", "sprints_session=tok1; Path=/"),
                            ],
                            b"CHUNK01|",
                            send_body,
                        )
                        .await;
                    }
                    "/gcs-media/videos/179/stream_0/segment-02.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[
                                ("Content-Type", "video/mp2t"),
                                ("Set-Cookie", "sprints_session=tok2; Path=/"),
                            ],
                            b"CHUNK02|",
                            send_body,
                        )
                        .await;
                    }
                    "/gcs-media/videos/179/stream_0/segment-03.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            b"CHUNK03",
                            send_body,
                        )
                        .await;
                    }
                    _ => {
                        write_response(&mut stream, "404 Not Found", &[], b"", send_body).await;
                    }
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    // Start from segment-02.ts to prove Mode B normalizes back to segment-01.ts.
    let url = format!("http://{addr}/gcs-media/videos/179/stream_0/segment-02.ts");

    let job = eng
        .enqueue(
            DownloadRequest::new(&url, dir.path())
                .with_header("Cookie", "cf_clearance=cf_keep; sprints_session=tok0"),
        )
        .await
        .unwrap();
    let done = job.join().await.unwrap();

    assert_eq!(done.file_name, "segment-02.mp4");
    let bytes = tokio::fs::read(&done.path).await.unwrap();
    assert_eq!(bytes, b"CHUNK01|CHUNK02|CHUNK03");

    let gets = cookie_log.lock().unwrap().clone();
    assert_eq!(gets.len(), 4);
    assert_eq!(gets[0].0, "/gcs-media/videos/179/stream_0/segment-01.ts");
    assert!(
        gets[0].1.contains("cf_clearance=cf_keep") && gets[0].1.contains("sprints_session=tok0")
    );
    assert_eq!(gets[1].0, "/gcs-media/videos/179/stream_0/segment-02.ts");
    assert!(
        gets[1].1.contains("cf_clearance=cf_keep") && gets[1].1.contains("sprints_session=tok1")
    );
    assert_eq!(gets[2].0, "/gcs-media/videos/179/stream_0/segment-03.ts");
    assert!(
        gets[2].1.contains("cf_clearance=cf_keep") && gets[2].1.contains("sprints_session=tok2")
    );
    assert_eq!(gets[3].0, "/gcs-media/videos/179/stream_0/segment-04.ts");
}

#[tokio::test]
async fn hls_pause_and_resume_continues_from_last_completed_segment() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let seg2_started = Arc::new(Notify::new());
    let (seg2_tx, seg2_rx) = tokio::sync::watch::channel(false);
    let seg2_started_srv = seg2_started.clone();
    let gets: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let gets_srv = gets.clone();

    tokio::spawn(async move {
        let seg2_attempt = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        while let Ok((mut stream, _)) = listener.accept().await {
            let log = gets_srv.clone();
            let s2_started = seg2_started_srv.clone();
            let mut s2_gate = seg2_rx.clone();
            let s2_count = seg2_attempt.clone();
            tokio::spawn(async move {
                let (method, path, _) = read_http_head(&mut stream).await;
                if method == "GET" {
                    log.lock().unwrap().push(path.clone());
                }
                match path.as_str() {
                    "/s/seg-01.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            b"PART1-",
                            true,
                        )
                        .await;
                    }
                    "/s/seg-02.ts" => {
                        if s2_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                            s2_started.notify_one();
                            while !*s2_gate.borrow() {
                                if s2_gate.changed().await.is_err() {
                                    break;
                                }
                            }
                        }
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            b"PART2-",
                            true,
                        )
                        .await;
                    }
                    "/s/seg-03.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            b"PART3",
                            true,
                        )
                        .await;
                    }
                    _ => write_response(&mut stream, "404 Not Found", &[], b"", true).await,
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let url = format!("http://{addr}/s/index.m3u8");
    let segs = vec![
        format!("http://{addr}/s/seg-01.ts"),
        format!("http://{addr}/s/seg-02.ts"),
        format!("http://{addr}/s/seg-03.ts"),
    ];

    let job = eng
        .enqueue(
            DownloadRequest::new(&url, dir.path())
                .with_file_name("Resumed.mp4")
                .with_segment_urls(segs),
        )
        .await
        .unwrap();

    // Wait until segment 1 is checkpointed and segment 2 request hits the server gate.
    seg2_started.notified().await;
    loop {
        let snap = job.snapshot().await.unwrap();
        if snap.downloaded >= 6 {
            break;
        }
        tokio::task::yield_now().await;
    }

    job.pause().await.unwrap();
    let paused_snap = job.snapshot().await.unwrap();
    assert_eq!(paused_snap.state, JobState::Paused);
    assert_eq!(paused_snap.downloaded, 6);

    // Release the gate, resume, and verify seg-01 is skipped.
    let _ = seg2_tx.send(true);
    job.resume().await.unwrap();
    let done = job.join().await.unwrap();

    let bytes = tokio::fs::read(&done.path).await.unwrap();
    assert_eq!(bytes, b"PART1-PART2-PART3");

    let recorded = gets.lock().unwrap().clone();
    assert_eq!(
        recorded
            .iter()
            .filter(|p| p.as_str() == "/s/seg-01.ts")
            .count(),
        1,
        "segment-01 was already checkpointed and must not be re-fetched: {recorded:?}"
    );
}

#[tokio::test]
async fn hls_playlist_ramps_concurrently_and_reports_duration_and_estimate() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let in_flight = Arc::new(AtomicUsize::new(0));
    let (max_tx, mut max_rx) = tokio::sync::watch::channel(0usize);
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);

    let in_flight_srv = in_flight.clone();
    let max_tx_srv = max_tx.clone();

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let in_flight = in_flight_srv.clone();
            let max_tx = max_tx_srv.clone();
            let mut max_rx_req = max_tx_srv.subscribe();
            let mut release_rx = release_rx.clone();
            tokio::spawn(async move {
                let (_method, path, _) = read_http_head(&mut stream).await;
                let master_body = b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=2000000,RESOLUTION=1280x720\n720p/index.m3u8\n";
                let media_body = concat!(
                    "#EXTM3U\n",
                    "#EXT-X-TARGETDURATION:10\n",
                    "#EXTINF:10.0,\n",
                    "seg-01.ts\n",
                    "#EXTINF:10.0,\n",
                    "seg-02.ts\n",
                    "#EXTINF:10.0,\n",
                    "seg-03.ts\n",
                    "#EXTINF:10.0,\n",
                    "seg-04.ts\n",
                    "#EXT-X-ENDLIST\n",
                )
                .as_bytes();

                match path.as_str() {
                    "/master.m3u8" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "application/vnd.apple.mpegurl")],
                            master_body,
                            true,
                        )
                        .await;
                    }
                    "/720p/index.m3u8" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "application/vnd.apple.mpegurl")],
                            media_body,
                            true,
                        )
                        .await;
                    }
                    "/720p/seg-01.ts" => {
                        let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = max_tx.send_if_modified(|m| {
                            if cur > *m {
                                *m = cur;
                                true
                            } else {
                                false
                            }
                        });
                        let head = "HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nContent-Length: 200\r\nConnection: close\r\n\r\n";
                        let _ = stream.write_all(head.as_bytes()).await;
                        let _ = stream.write_all(&[b'1'; 100]).await;
                        let _ = stream.flush().await;
                        while *max_rx_req.borrow() < 2 {
                            if max_rx_req.changed().await.is_err() {
                                break;
                            }
                        }
                        let _ = stream.write_all(&[b'1'; 100]).await;
                        let _ = stream.shutdown().await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                    "/720p/seg-02.ts" | "/720p/seg-03.ts" | "/720p/seg-04.ts" => {
                        let byte = match path.as_str() {
                            "/720p/seg-02.ts" => b'2',
                            "/720p/seg-03.ts" => b'3',
                            _ => b'4',
                        };
                        let cur = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        let _ = max_tx.send_if_modified(|m| {
                            if cur > *m {
                                *m = cur;
                                true
                            } else {
                                false
                            }
                        });
                        while !*release_rx.borrow() {
                            if release_rx.changed().await.is_err() {
                                break;
                            }
                        }
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            &[byte; 200],
                            true,
                        )
                        .await;
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                    }
                    _ => write_response(&mut stream, "404 Not Found", &[], b"", true).await,
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let cfg = anchor_core::EngineConfig {
        max_conns: 4,
        ..common::config()
    };
    let eng = anchor_core::Engine::open(cfg, data.path()).await.unwrap();
    let url = format!("http://{addr}/master.m3u8");

    let job = eng
        .enqueue(DownloadRequest::new(&url, dir.path()).with_file_name("RampVideo.ts"))
        .await
        .unwrap();

    while *max_rx.borrow() < 2 {
        max_rx.changed().await.unwrap();
    }

    let mid_snap = loop {
        let s = job.snapshot().await.unwrap();
        if s.downloaded >= 200 && s.downloaded_duration_secs.is_some_and(|d| d >= 10.0) {
            break s;
        }
        tokio::task::yield_now().await;
    };

    assert_eq!(mid_snap.total, None);
    assert_eq!(mid_snap.duration_secs, Some(40.0));
    assert_eq!(mid_snap.downloaded_duration_secs, Some(10.0));
    assert_eq!(mid_snap.estimated_total, Some(800));
    assert!(
        *max_rx.borrow() >= 2,
        "expected >= 2 concurrent fragment fetches"
    );

    let _ = release_tx.send(true);
    let done = job.join().await.unwrap();
    let final_snap = job.snapshot().await.unwrap();
    assert_eq!(final_snap.total, Some(800));
    assert_eq!(final_snap.duration_secs, Some(40.0));
    assert_eq!(final_snap.downloaded_duration_secs, Some(40.0));

    let bytes = tokio::fs::read(&done.path).await.unwrap();
    assert_eq!(bytes.len(), 800);
    assert_eq!(&bytes[..200], &[b'1'; 200]);
    assert_eq!(&bytes[200..400], &[b'2'; 200]);
    assert_eq!(&bytes[400..600], &[b'3'; 200]);
    assert_eq!(&bytes[600..800], &[b'4'; 200]);
}

async fn run_segment_urls_duration_case(serve_m3u8: bool, durations: Option<Vec<f64>>) -> usize {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (release_tx, release_rx) = tokio::sync::watch::channel(false);
    let m3u8_hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let m3u8_hits_srv = m3u8_hits.clone();

    tokio::spawn(async move {
        use std::sync::atomic::Ordering;
        let playlist = concat!(
            "#EXTM3U\n",
            "#EXT-X-TARGETDURATION:10\n",
            "#EXTINF:10.0,\n",
            "seg-01.ts\n",
            "#EXTINF:10.0,\n",
            "seg-02.ts\n",
            "#EXTINF:10.0,\n",
            "seg-03.ts\n",
            "#EXTINF:10.0,\n",
            "seg-04.ts\n",
            "#EXT-X-ENDLIST\n",
        );
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut release_rx = release_rx.clone();
            let hits = m3u8_hits_srv.clone();
            tokio::spawn(async move {
                let (_method, path, _) = read_http_head(&mut stream).await;
                match path.as_str() {
                    "/stream/index.m3u8" => {
                        hits.fetch_add(1, Ordering::SeqCst);
                        if serve_m3u8 {
                            write_response(
                                &mut stream,
                                "200 OK",
                                &[("Content-Type", "application/vnd.apple.mpegurl")],
                                playlist.as_bytes(),
                                true,
                            )
                            .await;
                        } else {
                            write_response(&mut stream, "403 Forbidden", &[], b"blocked", true)
                                .await;
                        }
                    }
                    "/stream/seg-01.ts" => {
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            &[b'1'; 200],
                            true,
                        )
                        .await;
                    }
                    "/stream/seg-02.ts" | "/stream/seg-03.ts" | "/stream/seg-04.ts" => {
                        let byte = match path.as_str() {
                            "/stream/seg-02.ts" => b'2',
                            "/stream/seg-03.ts" => b'3',
                            _ => b'4',
                        };
                        while !*release_rx.borrow() {
                            if release_rx.changed().await.is_err() {
                                break;
                            }
                        }
                        write_response(
                            &mut stream,
                            "200 OK",
                            &[("Content-Type", "video/mp2t")],
                            &[byte; 200],
                            true,
                        )
                        .await;
                    }
                    _ => write_response(&mut stream, "404 Not Found", &[], b"", true).await,
                }
            });
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let url = format!("http://{addr}/stream/index.m3u8");
    let segs = vec![
        format!("http://{addr}/stream/seg-01.ts"),
        format!("http://{addr}/stream/seg-02.ts"),
        format!("http://{addr}/stream/seg-03.ts"),
        format!("http://{addr}/stream/seg-04.ts"),
    ];

    let mut req = DownloadRequest::new(&url, dir.path())
        .with_file_name("Clip.ts")
        .with_segment_urls(segs);
    if let Some(durs) = durations {
        req = req.with_segment_durations(durs);
    }

    let job = eng.enqueue(req).await.unwrap();
    let mid_snap = loop {
        let s = job.snapshot().await.unwrap();
        if s.downloaded >= 200 && s.downloaded_duration_secs.is_some_and(|d| d >= 10.0) {
            break s;
        }
        tokio::task::yield_now().await;
    };

    assert_eq!(mid_snap.total, None);
    assert_eq!(mid_snap.duration_secs, Some(40.0));
    assert_eq!(mid_snap.downloaded_duration_secs, Some(10.0));
    assert_eq!(mid_snap.estimated_total, Some(800));

    let _ = release_tx.send(true);
    let done = job.join().await.unwrap();
    let final_snap = job.snapshot().await.unwrap();
    assert_eq!(final_snap.total, Some(800));
    assert_eq!(final_snap.duration_secs, Some(40.0));
    assert_eq!(final_snap.downloaded_duration_secs, Some(40.0));

    let bytes = tokio::fs::read(&done.path).await.unwrap();
    assert_eq!(bytes.len(), 800);
    assert_eq!(&bytes[..200], &[b'1'; 200]);
    assert_eq!(&bytes[600..800], &[b'4'; 200]);

    m3u8_hits.load(std::sync::atomic::Ordering::SeqCst)
}

#[tokio::test]
async fn hls_segment_urls_with_durations_skips_blocked_manifest_and_reports_duration() {
    let hits = run_segment_urls_duration_case(false, Some(vec![10.0, 10.0, 10.0, 10.0])).await;
    assert_eq!(
        hits, 0,
        "supplied segment_durations avoids re-fetching m3u8"
    );
}

#[tokio::test]
async fn hls_segment_urls_without_durations_recovers_extinf_from_m3u8() {
    let hits = run_segment_urls_duration_case(true, None).await;
    assert_eq!(hits, 1, "missing durations recovers #EXTINF from m3u8");
}
