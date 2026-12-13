//! Browser-handoff request headers must reach the transfer.
//!
//! The browser extension hands the app the browser's own request headers. A signed link can be
//! scoped to the browser's `User-Agent` and `Cookie`; without them the first transfer request
//! lands on a sign-in page.

mod common;

use anchor_core::{DownloadRequest, Probe};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

async fn read_head(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut head = Vec::new();
    let mut buf = [0u8; 1024];
    while !head.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut buf).await.unwrap();
        if n == 0 {
            break;
        }
        head.extend_from_slice(&buf[..n]);
        if head.len() > 16 * 1024 {
            break;
        }
    }
    head
}

#[tokio::test]
async fn handoff_user_agent_and_cookie_reach_the_transfer() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let body = b"handoff";
    let (head_tx, head_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let head = read_head(&mut stream).await;
        let _ = head_tx.send(head);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        let _ = stream.write_all(body).await;
        let _ = stream.shutdown().await;
    });

    let url = format!("http://{addr}/payload.bin");
    let dir = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let eng = common::engine(data.path()).await;
    let facts = Probe {
        url: url::Url::parse(&url).unwrap(),
        total: Some(body.len() as u64),
        ranges_honoured: false,
        content_disposition: Some("attachment; filename=\"payload.bin\"".into()),
        content_type: Some("application/octet-stream".into()),
        etag: None,
        last_modified: None,
    };

    let job = eng
        .enqueue(
            DownloadRequest::new(&url, dir.path())
                .with_file_name("payload.bin")
                .with_probe(facts)
                .with_header("User-Agent", "Browser/1.0")
                .with_header("Cookie", "SID=secret"),
        )
        .await
        .unwrap();
    job.join().await.unwrap();

    let head = String::from_utf8_lossy(&head_rx.await.unwrap()).to_ascii_lowercase();
    assert!(
        head.contains("user-agent: browser/1.0"),
        "the browser's User-Agent must be replayed: {head}"
    );
    assert!(
        head.contains("cookie: sid=secret"),
        "the browser's Cookie must be replayed: {head}"
    );
    assert!(
        !head.contains("range:"),
        "fresh transfer should open with a plain GET; only children are ranged: {head}"
    );
}
