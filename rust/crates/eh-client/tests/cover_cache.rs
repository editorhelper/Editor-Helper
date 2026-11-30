use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};
use eh_client::cover_cache::CoverCache;
use std::future::IntoFuture;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

#[derive(Default)]
struct Server {
    calls: AtomicUsize,
    version: AtomicUsize,
    fail: AtomicUsize,
}
async fn image(State(s): State<Arc<Server>>, headers: HeaderMap) -> Response {
    s.calls.fetch_add(1, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(80)).await;
    if s.fail.load(Ordering::SeqCst) > 0 {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let version = s.version.load(Ordering::SeqCst).to_string();
    if headers.get("if-none-match").and_then(|h| h.to_str().ok()) == Some(&version) {
        return StatusCode::NOT_MODIFIED.into_response();
    }
    ([("etag", version.clone())], format!("image-{version}")).into_response()
}
async fn server() -> (String, Arc<Server>, tokio::task::JoinHandle<std::io::Result<()>>) {
    let state = Arc::new(Server::default());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/image", listener.local_addr().unwrap());
    let router = Router::new()
        .route("/image", get(image))
        .route("/huge", get(|| async { vec![0u8; eh_client::cover_cache::MAX_IMAGE_BYTES + 1] }))
        .with_state(state.clone());
    let task = tokio::spawn(axum::serve(listener, router).into_future());
    (url, state, task)
}

#[tokio::test]
async fn deduplicates_concurrent_loads_and_persists_after_restart() {
    let root = tempfile::tempdir().unwrap();
    let (url, state, task) = server().await;
    let cache = CoverCache::new(root.path().into());
    let start = Instant::now();
    let mut tasks = Vec::new();
    for _ in 0..30 {
        let cache = cache.clone();
        let url = url.clone();
        tasks.push(tokio::spawn(async move { cache.load(&url).await.unwrap() }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), b"image-0");
    }
    let first = start.elapsed();
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    let reopened = CoverCache::new(root.path().into());
    let start = Instant::now();
    assert_eq!(reopened.load(&url).await.unwrap(), b"image-0");
    println!("cover_fixture first_30_ms={:.3}, warm_disk_ms={:.3}, http_requests=1", first.as_secs_f64() * 1000., start.elapsed().as_secs_f64() * 1000.);
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);
    task.abort();
}

#[tokio::test]
async fn revalidates_and_invalidates_same_url_without_losing_offline_copy() {
    let root = tempfile::tempdir().unwrap();
    let (url, state, task) = server().await;
    let cache = CoverCache::with_ttl(root.path().into(), Duration::ZERO);
    assert_eq!(cache.load(&url).await.unwrap(), b"image-0");
    assert_eq!(cache.load(&url).await.unwrap(), b"image-0"); // 304
    state.version.store(1, Ordering::SeqCst);
    assert_eq!(cache.load(&url).await.unwrap(), b"image-1");
    state.fail.store(1, Ordering::SeqCst);
    assert!(cache.load(&url).await.is_err());
    let cached = cache.cached(&url).await.unwrap();
    assert!(cached.stale);
    assert_eq!(cached.bytes, b"image-1");
    task.abort();
}

#[tokio::test]
async fn corrupt_body_is_refetched_and_size_rejected() {
    let root = tempfile::tempdir().unwrap();
    let (url, state, task) = server().await;
    let cache = CoverCache::new(root.path().into());
    cache.load(&url).await.unwrap();
    let image = std::fs::read_dir(root.path()).unwrap().filter_map(Result::ok).find(|e| e.path().extension().is_some_and(|e| e == "image")).unwrap().path();
    std::fs::write(image, b"corrupt").unwrap();
    assert!(cache.cached(&url).await.is_none());
    assert_eq!(cache.load(&url).await.unwrap(), b"image-0");
    assert_eq!(state.calls.load(Ordering::SeqCst), 3); // conditional 304, then unconditional recovery
    assert!(cache.load(&url.replace("/image", "/huge")).await.is_err());
    assert!(cache.load("http://example.com/image").await.is_err());
    task.abort();
}

#[tokio::test]
async fn failed_atomic_replace_leaves_no_temp_files_and_still_displays_download() {
    use sha2::{Digest,Sha256};
    let root=tempfile::tempdir().unwrap();let(url,_,task)=server().await;
    let key=hex::encode(Sha256::digest(url.as_bytes()));
    // An owned directory at the destination reproduces a failed rename without changing ACLs.
    std::fs::create_dir(root.path().join(format!("{key}.image"))).unwrap();
    let cache=CoverCache::new(root.path().into());
    assert_eq!(cache.load(&url).await.unwrap(),b"image-0");
    assert!(!std::fs::read_dir(root.path()).unwrap().filter_map(Result::ok).any(|e|e.path().extension().is_some_and(|e|e=="tmp")));
    task.abort();
}

#[tokio::test]
async fn clock_rollback_does_not_make_a_cover_immutable() {
    let root=tempfile::tempdir().unwrap();let(url,state,task)=server().await;
    let cache=CoverCache::new(root.path().into());cache.load(&url).await.unwrap();
    let meta=std::fs::read_dir(root.path()).unwrap().filter_map(Result::ok).find(|e|e.path().extension().is_some_and(|e|e=="json")).unwrap().path();
    let mut json:serde_json::Value=serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
    json["checked"]=serde_json::json!(u64::MAX);
    std::fs::write(meta,serde_json::to_vec(&json).unwrap()).unwrap();
    assert!(cache.cached(&url).await.unwrap().stale);
    assert_eq!(cache.load(&url).await.unwrap(),b"image-0");
    assert_eq!(state.calls.load(Ordering::SeqCst),2);
    task.abort();
}

#[tokio::test]
async fn disk_cache_file_count_is_bounded() {
    let root=tempfile::tempdir().unwrap();let(url,_,task)=server().await;
    for n in 0..513 {std::fs::write(root.path().join(format!("{n:064x}.image")),b"fixture").unwrap();}
    let cache=CoverCache::new(root.path().into());cache.load(&url).await.unwrap();
    let count=std::fs::read_dir(root.path()).unwrap().filter_map(Result::ok).filter(|e|e.path().extension().is_some_and(|e|e=="image" || e=="tmp")).count();
    assert!(count<=512);
    task.abort();
}

#[tokio::test]
async fn canceled_load_releases_its_source_lock() {
    let root=tempfile::tempdir().unwrap();let(url,state,task)=server().await;
    let cache=CoverCache::new(root.path().into());
    let pending={let cache=cache.clone();let url=url.clone();tokio::spawn(async move{cache.load(&url).await})};
    tokio::time::timeout(Duration::from_secs(5),async {
        while state.calls.load(Ordering::SeqCst)==0 {tokio::time::sleep(Duration::from_millis(1)).await;}
    }).await.unwrap();
    pending.abort();let _=pending.await;
    assert_eq!(tokio::time::timeout(Duration::from_secs(2),cache.load(&url)).await.unwrap().unwrap(),b"image-0");
    task.abort();
}
