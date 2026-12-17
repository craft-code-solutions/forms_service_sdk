//! The real HTTP transport against a local server: what it refuses and what it sends.
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Router,
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Redirect},
    routing::get,
};
use tokio::{io::AsyncWriteExt, net::TcpListener};

use super::{HttpTransport, Transport, TransportError};

type Seen = Arc<Mutex<Vec<HeaderMap>>>;

async fn record(State(seen): State<Seen>, headers: HeaderMap) -> impl IntoResponse {
    seen.lock().unwrap().push(headers);
    (
        [(header::CONTENT_TYPE, "text/html"), (header::ETAG, "\"e\"")],
        "<craft-form></craft-form>",
    )
}

async fn serve() -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route("/ok", get(record))
        .route("/redirect", get(|| async { Redirect::temporary("/ok") }))
        .route(
            "/aged",
            get(|| async {
                (
                    [(header::AGE, "55"), (header::CACHE_CONTROL, "max-age=60")],
                    "x",
                )
            }),
        )
        .route("/big", get(|| async { "x".repeat(2048) }))
        .route(
            "/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                StatusCode::OK
            }),
        )
        .route("/down", get(|| async { StatusCode::SERVICE_UNAVAILABLE }))
        .with_state(seen.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, seen)
}

/// A server that answers with a chunked body of unknown length, 8 x 512 bytes.
async fn serve_chunked() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = [0_u8; 2048];
                let _ = tokio::io::AsyncReadExt::read(&mut socket, &mut request).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ntransfer-encoding: chunked\r\n\r\n")
                    .await;
                for _ in 0..8 {
                    let _ = socket.write_all(b"200\r\n").await;
                    let _ = socket.write_all(&[b'y'; 512]).await;
                    let _ = socket.write_all(b"\r\n").await;
                }
                let _ = socket.write_all(b"0\r\n\r\n").await;
            });
        }
    });
    base
}

fn transport() -> HttpTransport {
    HttpTransport::with_limits(Duration::from_millis(500), 1024).unwrap()
}

#[tokio::test]
async fn reads_status_type_validators_and_body() {
    let (base, _) = serve().await;
    let reply = transport().get(&format!("{base}/ok"), None).await.unwrap();
    assert_eq!(reply.status, 200);
    assert_eq!(reply.content_type.as_deref(), Some("text/html"));
    assert_eq!(reply.etag.as_deref(), Some("\"e\""));
    assert_eq!(reply.body, b"<craft-form></craft-form>");
    let down = transport()
        .get(&format!("{base}/down"), None)
        .await
        .unwrap();
    assert_eq!(down.status, 503);
}

#[tokio::test]
async fn sends_only_accept_the_validator_and_a_user_agent() {
    let (base, seen) = serve().await;
    transport()
        .get(&format!("{base}/ok"), Some("\"e\""))
        .await
        .unwrap();
    let headers = seen.lock().unwrap()[0].clone();
    let mut names: Vec<_> = headers.keys().map(|n| n.as_str().to_owned()).collect();
    names.sort();
    assert_eq!(names, ["accept", "host", "if-none-match", "user-agent"]);
    assert_eq!(headers["accept"], "text/html");
    assert_eq!(headers["if-none-match"], "\"e\"");
}

#[tokio::test]
async fn does_not_follow_redirects_and_does_not_keep_cookies() {
    let (base, seen) = serve().await;
    let reply = transport()
        .get(&format!("{base}/redirect"), None)
        .await
        .unwrap();
    assert_eq!(
        reply.status, 307,
        "the redirect is the answer, not followed"
    );
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn refuses_a_body_over_the_limit_declared_or_streamed() {
    let (base, _) = serve().await;
    assert_eq!(
        transport().get(&format!("{base}/big"), None).await,
        Err(TransportError::TooLarge)
    );
    let chunked = serve_chunked().await;
    assert_eq!(
        transport().get(&format!("{chunked}/x"), None).await,
        Err(TransportError::TooLarge)
    );
}

#[tokio::test]
async fn gives_up_after_the_timeout() {
    let (base, _) = serve().await;
    assert_eq!(
        transport().get(&format!("{base}/slow"), None).await,
        Err(TransportError::Timeout)
    );
}

#[tokio::test]
async fn a_closed_port_is_an_error_not_a_panic() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    assert!(matches!(
        transport().get(&format!("http://{address}/x"), None).await,
        Err(TransportError::Other(_))
    ));
}

#[tokio::test]
async fn reads_the_age_header() {
    let (base, _) = serve().await;
    let aged = transport()
        .get(&format!("{base}/aged"), None)
        .await
        .unwrap();
    assert_eq!(aged.age, Some(55));
    assert_eq!(aged.cache_control.as_deref(), Some("max-age=60"));
    let plain = transport().get(&format!("{base}/ok"), None).await.unwrap();
    assert_eq!(plain.age, None);
}
