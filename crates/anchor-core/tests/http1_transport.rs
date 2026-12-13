//! HTTP transport guarantees for the transfer client (ADR-0096).
//!
//! The client must speak HTTP/1.1, and hyper must never return a response that was only
//! partially read to the keep-alive pool. The first test proves the dirty-socket rule; the
//! second proves the clean-socket reuse that keeps the slice handoff warm. Both are loopback
//! only and need no internet.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn read_request(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if buffer.len() > 16 * 1024 {
            break;
        }
    }
    Ok(buffer)
}

#[tokio::test]
async fn a_partially_read_response_is_not_reused() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let accepted = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn({
        let accepted = accepted.clone();
        async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    continue;
                };
                let id = accepted.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(async move {
                    let _ = read_request(&mut socket).await;
                    if id == 0 {
                        // More bytes than the client will read before dropping the response.
                        let length = 1024 * 1024;
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: keep-alive\r\n\r\n"
                        );
                        if socket.write_all(header.as_bytes()).await.is_err() {
                            return;
                        }
                        let chunk = vec![0u8; 64 * 1024];
                        for _ in 0..(length / chunk.len()) {
                            if socket.write_all(&chunk).await.is_err() {
                                return;
                            }
                        }
                    } else {
                        let body = b"second response";
                        let header = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = socket.write_all(header.as_bytes()).await;
                        let _ = socket.write_all(body).await;
                    }
                });
            }
        }
    });

    let client = reqwest::Client::builder().http1_only().build()?;
    let first = client.get(format!("http://{address}/first")).send().await?;
    let mut first = first;
    let chunk = first.chunk().await?.expect("the first body has a chunk");
    assert!(!chunk.is_empty(), "the first body must deliver bytes");
    // Drop the response after one chunk: its body is deliberately incomplete.
    drop(first);
    tokio::time::sleep(Duration::from_millis(100)).await;

    let second = tokio::time::timeout(
        Duration::from_secs(5),
        client.get(format!("http://{address}/second")).send(),
    )
    .await
    .map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the second request hung on a dirty pooled connection",
        )
    })??;
    assert_eq!(second.text().await?, "second response");
    assert!(
        accepted.load(Ordering::SeqCst) >= 2,
        "hyper reused a connection whose response body was not fully read"
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn a_fully_read_response_is_reused() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let requests = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let server = tokio::spawn({
        let requests = requests.clone();
        let connections = connections.clone();
        async move {
            let (mut socket, _) = listener.accept().await?;
            connections.fetch_add(1, Ordering::SeqCst);
            loop {
                let request = read_request(&mut socket).await?;
                if request.is_empty() {
                    break;
                }
                requests.fetch_add(1, Ordering::SeqCst);
                let body = b"ok";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n",
                    body.len()
                );
                socket.write_all(header.as_bytes()).await?;
                socket.write_all(body).await?;
                if requests.load(Ordering::SeqCst) >= 2 {
                    break;
                }
            }
            Ok::<(), std::io::Error>(())
        }
    });

    let client = reqwest::Client::builder().http1_only().build()?;
    let first = client.get(format!("http://{address}/one")).send().await?;
    assert!(
        first
            .extensions()
            .get::<hyper_util::client::legacy::connect::HttpInfo>()
            .is_some(),
        "the local-port telemetry extension must be present"
    );
    assert_eq!(first.text().await?, "ok");
    // Let hyper return the completed connection to the pool before asking again.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let second = tokio::time::timeout(
        Duration::from_secs(5),
        client.get(format!("http://{address}/two")).send(),
    )
    .await
    .map_err(|_| {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the second request did not reuse the pooled connection",
        )
    })??;
    assert_eq!(second.text().await?, "ok");
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    assert_eq!(
        connections.load(Ordering::SeqCst),
        1,
        "a fully read response must return its socket to the keep-alive pool"
    );
    server.abort();
    Ok(())
}
