use axum::{extract::State, routing::get, Json, Router};
use eh_client::{
    catalog::RemoteCatalog,
    session::{MemorySecrets, SessionService},
};
use serde_json::json;
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

#[tokio::test]
async fn simultaneous_startup_and_tab_requests_share_catalog_fetch() {
    let calls = Arc::new(AtomicUsize::new(0));
    let router = Router::new()
        .route(
            "/api/v1/catalog",
            get(|State(calls): State<Arc<AtomicUsize>>| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(150)).await;
                Json(json!({"resources":[{"id":"a","title":"A","application":"After Effects","type":"Script"}]}))
            }),
        )
        .with_state(calls.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let root = tempfile::tempdir().unwrap();
    let session = SessionService::new(&base, Arc::new(MemorySecrets::default()), "fixture-device-0123456789".into(), "fixture".into());
    let catalog = Arc::new(RemoteCatalog::new(&base, session, root.path().into()).unwrap());
    let mut tasks = Vec::new();
    for _ in 0..20 {
        let catalog = catalog.clone();
        tasks.push(tokio::spawn(async move { catalog.all().await.unwrap() }));
    }
    for task in tasks {
        assert_eq!(task.await.unwrap()[0].id, "a");
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    server.abort();
}
