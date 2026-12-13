//! Session-credential refresh (RFC-level behaviour the runner needs to outlive
//! `runner_register_token_ttl_hours`, 24 h by default).
//!
//! These pin the runner half of the contract: a 401 is routine and refreshes
//! through registration; a rejected refresh surfaces as a fatal error instead
//! of a retry loop; and two loops refreshing at once register exactly once.

use runner::client::register::refresh_registration;
use runner::config::Config;
use runner::Session;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;

/// One Manager stand-in: records each request and answers with the next scripted
/// status. `requests` keeps the raw headers+bodies for assertions.
async fn manager(
    replies: Vec<u16>,
) -> (
    SocketAddr,
    Arc<StdMutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests: Arc<StdMutex<Vec<String>>> = Arc::new(StdMutex::new(Vec::new()));
    let record = requests.clone();
    let handle = tokio::spawn(async move {
        let mut replies = replies.into_iter();
        loop {
            let accepted =
                tokio::time::timeout(std::time::Duration::from_secs(5), listener.accept()).await;
            let (mut stream, _) = match accepted {
                Ok(Ok(inner)) => inner,
                _ => break,
            };
            let request = read_http_request(&mut stream).await;
            record.lock().unwrap().push(request);
            let Some(status) = replies.next() else {
                break;
            };
            let (reason, body) = match status {
                200 => (
                    "OK",
                    r#"{"data":{"runner_id":"r-1","token":"fresh-jwt","policy":{}}}"#,
                ),
                401 => (
                    "Unauthorized",
                    r#"{"code":4001,"message":"invalid or expired token"}"#,
                ),
                _ => (
                    "Forbidden",
                    r#"{"code":4003,"message":"runner role required"}"#,
                ),
            };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    (addr, requests, handle)
}

async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
    use tokio::io::AsyncReadExt;
    let mut request = Vec::new();
    let mut buf = [0_u8; 4096];
    let header_end = loop {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0, "connection closed before complete HTTP headers");
        request.extend_from_slice(&buf[..n]);
        if let Some(pos) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&request[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    while request.len() < header_end + content_length {
        let n = stream.read(&mut buf).await.unwrap();
        assert!(n > 0, "connection closed before complete HTTP body");
        request.extend_from_slice(&buf[..n]);
    }
    String::from_utf8_lossy(&request).into_owned()
}

/// Config whose cached credential is the token the caller presented, so the
/// refresh sends exactly that token (the Manager verifies it, expiry ignored).
fn config_with_cached(addr: SocketAddr, token: &str) -> Config {
    let dir = tempfile::tempdir().unwrap().keep();
    let mut config = Config::default();
    config.runner.manager_url = format!("http://{addr}");
    config.runner.name = "lab-runner-01".into();
    config.runner.register_token.clear();
    config.runner.workspace_dir = dir.join("workspace").to_string_lossy().into_owned();
    config.runner.token_cache_path = dir
        .join("state/runner-token")
        .to_string_lossy()
        .into_owned();
    runner::client::register::cache_token(&config, token).unwrap();
    config
}

#[tokio::test]
async fn refresh_sends_the_cached_token_and_returns_the_new_one() {
    let (addr, requests, server) = manager(vec![200]).await;
    let config = config_with_cached(addr, "expired-but-genuine-jwt");

    let refreshed = refresh_registration(&reqwest::Client::new(), &config, "stale-arg-jwt")
        .await
        .expect("a valid previous JWT refreshes");
    assert_eq!(refreshed.token, "fresh-jwt");

    let request = requests.lock().unwrap()[0].clone();
    assert!(
        request.starts_with("POST /api/v1/runners/register "),
        "{request}"
    );
    // The cache wins over the caller's argument: it is the credential the
    // Manager has a hash of.
    assert!(
        request.contains("authorization: Bearer expired-but-genuine-jwt"),
        "{request}"
    );
    assert!(!request.contains("stale-arg-jwt"), "{request}");
    // The one-shot register token was consumed long ago — a refresh must not
    // rely on it.
    assert!(request.contains(r#""register_token":"""#), "{request}");
    server.await.unwrap();
}

#[tokio::test]
async fn rejected_refresh_is_an_error_not_a_retry() {
    let (addr, _requests, server) = manager(vec![401]).await;
    let config = config_with_cached(addr, "revoked-jwt");

    let error = refresh_registration(&reqwest::Client::new(), &config, "revoked-jwt")
        .await
        .expect_err("a revoked runner cannot refresh");
    let message = error.to_string();
    assert!(message.contains("401"), "{message}");
    server.await.unwrap();
}

#[tokio::test]
async fn a_runner_role_refusal_is_also_fatal() {
    let (addr, _requests, server) = manager(vec![403]).await;
    let config = config_with_cached(addr, "not-a-runner-jwt");

    let error = refresh_registration(&reqwest::Client::new(), &config, "not-a-runner-jwt")
        .await
        .expect_err("403 is not retried");
    assert!(error.to_string().contains("403"), "{error}");
    server.await.unwrap();
}

#[tokio::test]
async fn concurrent_refreshes_register_once() {
    let (addr, requests, server) = manager(vec![200]).await;
    let config = config_with_cached(addr, "expired-jwt");
    let session = Session::new("expired-jwt".into());
    let client = reqwest::Client::new();

    // Both loops notice the 401 at the same moment.
    let (a, b) = tokio::join!(
        session.refresh(&client, &config, "expired-jwt"),
        session.refresh(&client, &config, "expired-jwt"),
    );
    assert_eq!(a.unwrap().token, "fresh-jwt");
    assert_eq!(b.unwrap().token, "fresh-jwt");
    assert_eq!(session.token().await, "fresh-jwt");

    let count = requests.lock().unwrap().len();
    assert_eq!(count, 1, "one registration for two racing refreshes");
    drop(server);
}

#[tokio::test]
async fn refresh_with_a_token_already_replaced_is_a_no_op() {
    let (addr, requests, server) = manager(vec![200]).await;
    let config = config_with_cached(addr, "expired-jwt");
    let session = Session::new("already-current-jwt".into());

    // The caller presents a stale token, but the session moved on.
    let refreshed = session
        .refresh(&reqwest::Client::new(), &config, "expired-jwt")
        .await
        .unwrap();
    assert_eq!(refreshed.token, "already-current-jwt");
    assert_eq!(
        requests.lock().unwrap().len(),
        0,
        "no needless registration"
    );
    drop(server);
}
