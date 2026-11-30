//! Delayed responses must never mutate another account's state or remove its token.
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::get,
    Json, Router,
};
use eh_client::session::{MemorySecrets, SecretStore, SessionService};
use serde_json::json;
use std::sync::Arc;
use tokio::sync::Notify;

async fn delayed_response_does_not_change_new_session(status: StatusCode, access: bool) {
    let seen = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    async fn handler(
        State((seen, release, status)): State<(Arc<Notify>, Arc<Notify>, StatusCode)>,
        headers: HeaderMap,
    ) -> (StatusCode, Json<serde_json::Value>) {
        if headers.get("authorization").unwrap() == "Bearer old" {
            seen.notify_one();
            release.notified().await;
            return (status, Json(json!({"id":1,"displayName":"Old","role":"Owner"})));
        }
        (StatusCode::OK, Json(json!({"id":2,"displayName":"New","role":"User"})))
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(
        axum::serve(listener, Router::new().route("/api/v1/auth/session", get(handler)).with_state((seen.clone(), release.clone(), status))).into_future(),
    );
    let secrets = Arc::new(MemorySecrets::default());
    secrets.save("session.bin", b"old");
    let service = SessionService::new(&base, secrets.clone(), "test-device-0123456789".into(), "test".into());
    let old = service.clone();
    let pending = tokio::spawn(async move {
        if access {
            let _ = old.ensure_access().await;
        } else {
            old.restore().await;
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), seen.notified()).await.unwrap();
    secrets.save("session.bin", b"new");
    assert_eq!(service.restore().await.unwrap().id, 2);
    release.notify_one();
    pending.await.unwrap();
    assert_eq!(service.token().as_deref(), Some("new"));
    assert_eq!(service.current_user().unwrap().id, 2);
    assert!(!service.is_restricted());
    task.abort();
}

#[tokio::test]
async fn rejected_old_restore_cannot_delete_new_session() {
    delayed_response_does_not_change_new_session(StatusCode::UNAUTHORIZED, false).await;
}

#[tokio::test]
async fn old_success_cannot_replace_new_identity_or_role() {
    delayed_response_does_not_change_new_session(StatusCode::OK, false).await;
    delayed_response_does_not_change_new_session(StatusCode::OK, true).await;
}

#[tokio::test]
async fn old_access_denial_cannot_ban_or_remove_new_account() {
    delayed_response_does_not_change_new_session(StatusCode::LOCKED, true).await;
    delayed_response_does_not_change_new_session(StatusCode::UNAUTHORIZED, true).await;
}

#[tokio::test]
async fn delayed_logout_cannot_clear_a_later_login() {
    let seen = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let pair = (seen.clone(), release.clone());
    let router = Router::new()
        .route("/api/v1/auth/session", get(|| async { Json(json!({"id":2,"role":"User"})) }))
        .route(
            "/api/v1/auth/logout",
            axum::routing::post(|State((seen, release)): State<(Arc<Notify>, Arc<Notify>)>| async move {
                seen.notify_one();
                release.notified().await;
                StatusCode::NO_CONTENT
            }),
        )
        .with_state(pair);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(axum::serve(listener, router).into_future());
    let secrets = Arc::new(MemorySecrets::default());
    secrets.save("session.bin", b"old");
    let service = SessionService::new(&base, secrets.clone(), "fixture-device-0123456789".into(), "fixture".into());
    let old = service.clone();
    let pending = tokio::spawn(async move {
        old.logout().await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), seen.notified()).await.unwrap();
    secrets.save("session.bin", b"new");
    assert_eq!(service.restore().await.unwrap().id, 2);
    release.notify_one();
    pending.await.unwrap();
    assert_eq!(service.token().as_deref(), Some("new"));
    assert_eq!(service.current_user().unwrap().id, 2);
    task.abort();
}

use std::future::IntoFuture;
