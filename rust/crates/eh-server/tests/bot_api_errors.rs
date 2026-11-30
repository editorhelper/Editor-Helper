//! Failure fixtures are local HTTP servers; never use a real bot token or polling.
use axum::{http::StatusCode, routing::post, Json, Router};
use eh_server::telegram::bot_api::BotApi;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const TOKEN: &str = "fixture-secret-token";

async fn fixture(app: Router) -> (BotApi, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = BotApi::new(TOKEN, &format!("http://{}", listener.local_addr().unwrap()));
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (api, task)
}

#[tokio::test]
async fn api_error_description_cannot_echo_the_bot_token() {
    let app =
        Router::new().fallback(post(|| async { (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"description":format!("rejected /bot{TOKEN}/getMe")}))) }));
    let (api, task) = fixture(app).await;
    let error = api.get_me().await.unwrap_err().to_string();
    task.abort();
    assert!(!error.contains(TOKEN), "remote description must be scrubbed");
    assert!(error.contains("400"));
}

#[tokio::test]
async fn document_error_description_cannot_echo_the_bot_token() {
    let app = Router::new()
        .fallback(post(|| async { (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"description":format!("rejected /bot{TOKEN}/sendDocument")}))) }));
    let (api, task) = fixture(app).await;
    let error = api.send_document("1", "fixture.txt", b"fixture".to_vec(), None).await.unwrap_err().to_string();
    task.abort();
    assert!(!error.contains(TOKEN), "multipart errors must be scrubbed too");
    assert!(error.contains("400"));
}

#[tokio::test]
async fn missing_updates_result_is_not_successful_polling() {
    let (api, task) = fixture(Router::new().fallback(post(|| async { Json(json!({"ok":true})) }))).await;
    let result = api.get_updates(0, 0, &["message"]).await;
    task.abort();
    assert!(result.is_err(), "missing updates must not produce a healthy heartbeat");
}

#[tokio::test]
async fn valid_empty_updates_remain_successful() {
    let (api, task) = fixture(Router::new().fallback(post(|| async { Json(json!({"ok":true,"result":[]})) }))).await;
    let result = api.get_updates(0, 0, &["message"]).await;
    task.abort();
    assert!(result.unwrap().is_empty());
}

#[tokio::test]
async fn invalid_json_is_reported_as_a_protocol_error() {
    let (api, task) = fixture(Router::new().fallback(post(|| async { "not a JSON response" }))).await;
    let error = api.get_updates(0, 0, &["message"]).await.unwrap_err().to_string();
    task.abort();
    assert!(error.contains("invalid_response"), "HTTP 200 alone hides the protocol failure: {error}");
}

#[tokio::test]
async fn truncated_response_keeps_the_response_body_failure() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = BotApi::new(TOKEN, &format!("http://{}", listener.local_addr().unwrap()));
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 4096];
        let read = socket.read(&mut request).await.unwrap();
        assert!(read > 0, "the client closed the connection without a request");
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{").await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let error = api.get_me().await.unwrap_err().to_string();
    task.await.unwrap();
    assert!(error.contains("stage=response_body"), "lost the response read failure: {error}");
    assert!(!error.contains(TOKEN));
}

#[tokio::test]
async fn refused_connection_has_a_safe_transport_category() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = BotApi::new(TOKEN, &format!("http://{}", listener.local_addr().unwrap()));
    drop(listener);
    let error = api.get_me().await.unwrap_err().to_string();
    assert!(error.contains("transport=connect"), "transport cause must be actionable: {error}");
    assert!(!error.contains(TOKEN));
    assert!(!error.contains("127.0.0.1"));
}
