//! Интеграционные тесты HTTP API: сервер собирается в процессе со своей папкой данных,
//! Telegram Bot API, GitHub и посты канала подменены фейками. Проверяются сценарии
//! целиком: вход, избранное, админка, установки из постов с Range, обновления, лимиты.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode};
use axum::Router;
use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use eh_server::config::ServerConfig;
use eh_server::storage::PackageFile;
use eh_server::telegram::posts::{PostError, PostStore, TelegramPostLink};

mod access_cases {
    use super::*;
    use eh_server::auth::{access::UserStatus, identity::IdentityStore};

    async fn user_id(h: &Harness, token: &str) -> i64 {
        h.state.identity.authenticate(token).unwrap().unwrap().user.id
    }
    async fn from_ip(h: &Harness, token: &str, peer: &str, forwarded: &str) -> StatusCode {
        let mut req = Request::builder()
            .uri("/api/v1/auth/session")
            .header("authorization", format!("Bearer {token}"))
            .header("x-forwarded-for", forwarded)
            .header("cf-connecting-ip", forwarded)
            .header("x-role", "Owner")
            .body(Body::empty())
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(peer.parse::<SocketAddr>().unwrap()));
        h.router.clone().oneshot(req).await.unwrap().status()
    }
    #[tokio::test]
    async fn malformed_proxy_input_and_inflight_writes_are_denied() {
        let h = Harness::new(|c| c.behind_proxy = true).await;
        let owner = h.owner_token().await;
        let actor = user_id(&h, &owner).await;
        let token = h.dev_login("inflight-fixture").await;
        let id = user_id(&h, &token).await;
        for malformed in ["not-an-ip", "203.0.113.1, garbage", "203.0.113.1,,198.51.100.1"] {
            assert_eq!(from_ip(&h, &token, "127.0.0.1:1000", malformed).await, StatusCode::BAD_REQUEST);
        }
        assert!(h.state.identity.mutate_favorite_checked(&token, "fixture-before-ban", true).unwrap());
        h.state.identity.set_access(actor, id, UserStatus::Banned, "inflight fixture", None).unwrap();
        assert!(
            !h.state.identity.mutate_favorite_checked(&token, "fixture-after-ban", true).unwrap(),
            "transaction must recheck a previously authorized request"
        );
        assert!(!h.state.identity.set_access(actor, actor, UserStatus::Banned, "owner", None).unwrap().0);
        // Retention is enforced without needing another login from an old address.
        let connection = rusqlite::Connection::open(h.state.config.data_dir.join("identity.db")).unwrap();
        connection.execute("INSERT INTO user_ip_history VALUES(?1,'198.51.100.99','2000-01-01T00:00:00Z','2000-01-01T00:00:00Z')", [id]).unwrap();
        h.state.identity.prune_ip_history().unwrap();
        assert_eq!(connection.query_row("SELECT COUNT(*) FROM user_ip_history WHERE ip='198.51.100.99'", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }
    #[tokio::test]
    async fn global_ban_revokes_existing_sessions_denies_login_and_cannot_be_spoofed() {
        let h = Harness::new(|_| {}).await;
        let owner = h.owner_token().await;
        let token = h.dev_login("restricted-user").await;
        let id = user_id(&h, &token).await;
        let path = format!("/admin/api/users/{id}/status");
        let (s, _) = h.json("PUT", &path, Some(&owner), Some(json!({"status":"Banned","reason":""}))).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
        let (s, _) = h.json("PUT", &path, Some(&owner), Some(json!({"status":"Banned","reason":"fixture-only reason"}))).await;
        assert_eq!(s, StatusCode::OK);
        for endpoint in ["/api/v1/auth/session", "/api/v1/me/favorites", "/api/v1/updates/check", "/api/v1/resources/unknown/download", "/admin/api/users"] {
            let (s, _, body) =
                h.call("GET", endpoint, Some(&token), None, &[("x-role", "Owner"), ("x-admin-token", "fake"), ("x-forwarded-for", "127.0.0.1")]).await;
            assert_eq!(s, StatusCode::LOCKED, "{endpoint}");
            let value: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(value["code"], "ACCOUNT_RESTRICTED");
            assert_eq!(value["status"], "Banned");
        }
        assert!(h.state.identity.authenticate(&token).unwrap().is_none());
        let (_, challenge) = h.json("POST", "/api/v1/auth/dev/start", None, Some(json!({"displayName":"restricted-user"}))).await;
        let (s, _) = h.json("POST", "/api/v1/auth/dev/complete", None, Some(json!({"requestId":challenge["requestId"],"code":challenge["code"]}))).await;
        assert!(!s.is_success());
        let (s, _) = h.json("GET", &format!("/admin/api/users/{id}/access"), Some(&token), None).await;
        assert_eq!(s, StatusCode::LOCKED);
        let (_, details) = h.json("GET", &format!("/admin/api/users/{id}/access"), Some(&owner), None).await;
        assert_eq!(details["access"]["reason"], "fixture-only reason");
        assert!(details["access"]["changedBy"].is_i64());
        let (_, sessions) = h.json("GET", &format!("/admin/api/users/{id}/sessions"), Some(&owner), None).await;
        assert_eq!(sessions, json!([]));
        let (s, _) = h.json("PUT", &path, Some(&owner), Some(json!({"status":"Active","reason":"reviewed"}))).await;
        assert_eq!(s, StatusCode::OK);
        let (s, _) = h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "unban never resurrects tokens");
        let fresh = h.dev_login("restricted-user").await;
        assert_eq!(h.json("GET", "/api/v1/auth/session", Some(&fresh), None).await.0, StatusCode::OK);
        let (s, _) = h.json("POST", &format!("/admin/api/users/{id}/sessions/revoke"), Some(&owner), None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(h.json("GET", "/api/v1/auth/session", Some(&fresh), None).await.0, StatusCode::UNAUTHORIZED);
        let (_, audit) = h.json("GET", "/admin/api/audit", Some(&owner), None).await;
        let actions: Vec<_> = audit.as_array().unwrap().iter().filter_map(|v| v["action"].as_str()).collect();
        for expected in ["user.blocked", "user.unblocked", "user.sessions.revoked"] {
            assert!(actions.contains(&expected));
        }
    }
    #[tokio::test]
    async fn suspension_expires_but_previous_credentials_stay_revoked() {
        let h = Harness::new(|_| {}).await;
        let owner = h.owner_token().await;
        let actor = user_id(&h, &owner).await;
        let token = h.dev_login("suspended-user").await;
        let id = user_id(&h, &token).await;
        let until = (chrono::Utc::now() + chrono::Duration::seconds(1)).to_rfc3339();
        assert!(h.state.identity.set_access(actor, id, UserStatus::Suspended, "temporary fixture", Some(&until)).unwrap().0);
        assert_eq!(h.json("GET", "/api/v1/auth/session", Some(&token), None).await.0, StatusCode::LOCKED);
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        assert_eq!(h.state.identity.access_state(id).unwrap().status, UserStatus::Active);
        assert_eq!(h.json("GET", "/api/v1/auth/session", Some(&token), None).await.0, StatusCode::UNAUTHORIZED);
        h.dev_login("suspended-user").await;
    }
    #[tokio::test]
    async fn manual_ip_policy_respects_trust_chain_nat_and_owner_only_access() {
        let h = Harness::new(|c| c.behind_proxy = true).await;
        let owner = h.owner_token().await;
        let actor = user_id(&h, &owner).await;
        let first = h.dev_login("shared-first").await;
        let second = h.dev_login("shared-second").await;
        let id = user_id(&h, &first).await;
        assert_eq!(from_ip(&h, &first, "127.0.0.1:1000", "198.51.100.99,203.0.113.7").await, StatusCode::OK);
        assert_eq!(from_ip(&h, &second, "127.0.0.1:1000", "203.0.113.7").await, StatusCode::OK);
        h.state.identity.set_access(actor, id, UserStatus::Banned, "one account only", None).unwrap();
        assert_eq!(from_ip(&h, &second, "127.0.0.1:1000", "203.0.113.7").await, StatusCode::OK, "NAT neighbour not banned");
        let (s, _) =
            h.json("POST", "/admin/api/access/ip-rules", Some(&second), Some(json!({"cidr":"203.0.113.0/24","reason":"not owner","confirmImpact":true}))).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (_, impact) = h.json("POST", "/admin/api/access/ip-rules/preview", Some(&owner), Some(json!({"cidr":"203.0.113.0/24"}))).await;
        assert!(impact["affectedRecentConnections"].as_array().unwrap().len() >= 2);
        let (s, _) = h.json("POST", "/admin/api/access/ip-rules", Some(&owner), Some(json!({"cidr":"0.0.0.0/0","reason":"self","confirmImpact":true}))).await;
        assert_eq!(s, StatusCode::CONFLICT);
        let (s, _) = h
            .json("POST", "/admin/api/access/ip-rules", Some(&owner), Some(json!({"cidr":"203.0.113.0/24","reason":"manual fixture","confirmImpact":true})))
            .await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(from_ip(&h, &second, "203.0.113.7:1000", "198.51.100.1").await, StatusCode::FORBIDDEN, "untrusted peer cannot spoof XFF or CF header");
        assert_eq!(from_ip(&h, &second, "127.0.0.1:1000", "10.0.0.1,203.0.113.7").await, StatusCode::FORBIDDEN, "last untrusted hop wins");
        assert_eq!(from_ip(&h, &second, "198.51.100.1:1000", "203.0.113.7").await, StatusCode::OK, "untrusted header cannot frame someone else");
        let (_, rules) = h.json("GET", "/admin/api/access/ip-rules", Some(&owner), None).await;
        let rid = rules[0]["id"].as_i64().unwrap();
        assert_eq!(h.json("POST", &format!("/admin/api/access/ip-rules/{rid}/revoke"), Some(&owner), None).await.0, StatusCode::OK);
        assert_eq!(from_ip(&h, &second, "203.0.113.7:1000", "").await, StatusCode::OK);
        let (_, audit) = h.json("GET", "/admin/api/audit", Some(&owner), None).await;
        assert!(audit.as_array().unwrap().iter().any(|v| v["action"] == "ip.blocked"));
        assert!(audit.as_array().unwrap().iter().any(|v| v["action"] == "ip.unblocked"));
    }
    #[tokio::test]
    async fn access_revocation_stops_an_already_open_upstream_stream() {
        use axum::{middleware, routing::get};
        let h = Harness::new(|_| {}).await;
        let owner = h.owner_token().await;
        let actor = user_id(&h, &owner).await;
        let token = h.dev_login("stream-user").await;
        let id = user_id(&h, &token).await;
        let router = Router::new()
            .route(
                "/slow",
                get(|| async {
                    let chunks = stream::once(async { Ok::<_, std::io::Error>(Bytes::from_static(b"first")) }).chain(stream::pending());
                    axum::response::Response::builder().header("content-type", "application/octet-stream").body(Body::from_stream(chunks)).unwrap()
                }),
            )
            .layer(middleware::from_fn_with_state(h.state.clone(), eh_server::auth::access_http::gate));
        let req = Request::builder().uri("/slow").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        let mut body = router.oneshot(req).await.unwrap().into_body().into_data_stream();
        assert_eq!(body.next().await.unwrap().unwrap(), Bytes::from_static(b"first"));
        h.state.identity.set_access(actor, id, UserStatus::Banned, "stream fixture", None).unwrap();
        let event = tokio::time::timeout(std::time::Duration::from_secs(3), body.next()).await.expect("waiting upstream must not bypass revocation");
        assert!(event.unwrap().is_err());
    }
    #[test]
    fn migration_backs_up_existing_database_and_keeps_legacy_users() {
        let dir = tempfile::tempdir().unwrap();
        let c = rusqlite::Connection::open(dir.path().join("identity.db")).unwrap();
        c.execute_batch("CREATE TABLE users(id INTEGER PRIMARY KEY AUTOINCREMENT,telegram_id INTEGER UNIQUE,display_name TEXT NOT NULL,role TEXT NOT NULL,is_blocked INTEGER NOT NULL DEFAULT 0,is_beta_tester INTEGER NOT NULL DEFAULT 0,created_at TEXT NOT NULL,last_login_at TEXT); INSERT INTO users(display_name,role,is_blocked,created_at) VALUES('legacy','User',1,'2026-01-01T00:00:00Z');").unwrap();
        drop(c);
        let store = IdentityStore::open(dir.path(), 4, None, false).unwrap();
        assert_eq!(store.list_users(None).unwrap().len(), 1);
        assert_eq!(store.access_state(1).unwrap().status, UserStatus::Banned);
        let copies: Vec<_> = std::fs::read_dir(dir.path().join("backups")).unwrap().collect();
        assert_eq!(copies.len(), 1);
        let backup = rusqlite::Connection::open(copies[0].as_ref().unwrap().path()).unwrap();
        assert_eq!(backup.query_row("SELECT display_name FROM users WHERE id=1", [], |r| r.get::<_, String>(0)).unwrap(), "legacy");
    }
}

// ---------------------------------------------------------------- фейки

#[tokio::test]
async fn owner_searches_telegram_identity_and_can_restrict_the_matching_account() {
    use eh_server::auth::models::UserRole;
    async fn linked_login(h: &Harness, telegram: i64) -> String {
        let device = "profile-device-0123456789";
        let (status, start) = h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({"deviceId":device}))).await;
        assert_eq!(status, StatusCode::OK);
        let rid = start["requestId"].as_str().unwrap();
        h.state.identity.begin_telegram_confirmation(rid, telegram, None, Some("Profile Search Alice"), None).unwrap();
        h.state.identity.confirm_telegram_login(rid, telegram).unwrap();
        let (status, result) = h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({"requestId":rid,"deviceId":device}))).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        result["token"].as_str().unwrap().to_string()
    }
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    *h.bot.member_status.lock().unwrap() = "member".into();
    let telegram = 4_503_599_627_370_495_i64;
    let id = h.state.identity.create_user(Some(telegram), "Profile Search Alice", UserRole::User).unwrap();
    h.state.identity.create_user(Some(1_234_567_890_123), "Profile Search Bob", UserRole::User).unwrap();
    let token = linked_login(&h, telegram).await;
    let (s, session) = h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(session["telegramId"], telegram);
    assert_ne!(session["id"], telegram);
    let query = format!("/admin/api/users?q={telegram}");
    let (s, rows) = h.json("GET", &query, Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["id"], id);
    assert_eq!(rows[0]["status"], "Active");
    let (_, names) = h.json("GET", "/admin/api/users?q=Alice", Some(&owner), None).await;
    assert_eq!(names[0]["id"], id);
    let (_, missing) = h.json("GET", "/admin/api/users?q=999999999999999999", Some(&owner), None).await;
    assert_eq!(missing, json!([]));
    assert_eq!(h.json("GET", &query, Some(&token), None).await.0, StatusCode::FORBIDDEN);
    let path = format!("/admin/api/users/{id}/status");
    assert_eq!(h.json("PUT", &path, Some(&owner), Some(json!({"status":"Banned","reason":"search fixture only"}))).await.0, StatusCode::OK);
    let (_, rows) = h.json("GET", &query, Some(&owner), None).await;
    assert_eq!(rows[0]["status"], "Banned");
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(&token), None).await.0, StatusCode::LOCKED);
    assert_eq!(h.json("PUT", &path, Some(&owner), Some(json!({"status":"Active","reason":"fixture reviewed"}))).await.0, StatusCode::OK);
    let fresh = linked_login(&h, telegram).await;
    let (_, session) = h.json("GET", "/api/v1/auth/session", Some(&fresh), None).await;
    assert_eq!(session["telegramId"], telegram);
}

/// Посты канала: файлы в памяти, отдаются кусками по 7 байт (проверка склейки потока).
#[derive(Default)]
struct FakePosts {
    posts: Mutex<HashMap<i32, Vec<(String, Vec<u8>)>>>,
    texts: Mutex<HashMap<i32, String>>,
    photos: Mutex<HashMap<i32, Vec<u8>>>,
    fail_after_first: Mutex<bool>,
}

#[async_trait::async_trait]
impl PostStore for FakePosts {
    fn is_configured(&self) -> bool {
        true
    }
    async fn read_post_content(&self, link: &TelegramPostLink) -> Result<eh_server::telegram::posts::PostContent, PostError> {
        let files = self.read_post(link).await?;
        let text = self.texts.lock().unwrap().get(&link.message_id).cloned().unwrap_or_default();
        let photo = self.photos.lock().unwrap().get(&link.message_id).cloned().map(|b| ("cover.jpg".to_string(), b));
        Ok(eh_server::telegram::posts::PostContent { text, files, photo })
    }
    async fn read_post(&self, link: &TelegramPostLink) -> Result<Vec<PackageFile>, PostError> {
        let posts = self.posts.lock().unwrap();
        let files = posts.get(&link.message_id).ok_or_else(|| PostError("Пост не найден.".into()))?;
        Ok(files
            .iter()
            .enumerate()
            .map(|(i, (name, data))| PackageFile {
                name: name.clone(),
                size_bytes: data.len() as i64,
                message_id: link.message_id as i64 + i as i64,
                chat_id: Some(link.chat_key()),
                document_id: 1000 + i as i64,
                sha256: None,
            })
            .collect())
    }
    async fn open(&self, file: &PackageFile, offset: i64, count: i64) -> Result<BoxStream<'static, Result<Bytes, PostError>>, PostError> {
        let posts = self.posts.lock().unwrap();
        let data = posts.values().flatten().find(|(n, _)| *n == file.name).map(|(_, d)| d.clone()).ok_or_else(|| PostError("нет файла".into()))?;
        let slice = data[offset as usize..(offset + count) as usize].to_vec();
        let fail = *self.fail_after_first.lock().unwrap();
        let chunks: Vec<Result<Bytes, PostError>> =
            slice.chunks(7).enumerate().map(|(i, c)| if fail && i > 0 { Err(PostError("обрыв".into())) } else { Ok(Bytes::copy_from_slice(c)) }).collect();
        Ok(stream::iter(chunks).boxed())
    }
}

/// Bot API: запоминает отправленные сообщения, статус подписки задаётся тестом.
#[derive(Default)]
struct FakeBot {
    sent: Mutex<Vec<Value>>,
    member_status: Mutex<String>,
}

async fn start_fake_bot(bot: Arc<FakeBot>) -> String {
    use axum::extract::{Path, State};
    async fn handle(State(bot): State<Arc<FakeBot>>, Path((_token, method)): Path<(String, String)>, body: Bytes) -> axum::Json<Value> {
        let payload: Value = serde_json::from_slice(&body).unwrap_or(json!({}));
        let result = match method.as_str() {
            "getMe" => json!({ "id": 42, "is_bot": true, "first_name": "Bot", "username": "eh_test_bot" }),
            "getChat" => json!({ "id": -100, "type": "channel", "title": "Канал" }),
            "getChatMember" => json!({ "status": bot.member_status.lock().unwrap().clone(), "user": { "id": 1 } }),
            "sendMessage" => {
                bot.sent.lock().unwrap().push(payload.clone());
                json!({ "message_id": 1, "chat": { "id": 1, "type": "private" } })
            }
            "answerCallbackQuery" => json!(true),
            "getUpdates" => json!([]),
            _ => return axum::Json(json!({ "ok": false, "description": "Not Found" })),
        };
        axum::Json(json!({ "ok": true, "result": result }))
    }
    let app = Router::new().route("/{token}/{method}", axum::routing::post(handle)).with_state(bot);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    // Путь Bot API: {base}/bot{token}/{method} — в фейке «bot{token}» попадает в первый сегмент
    format!("http://{addr}")
}

async fn start_fake_github(releases: Value) -> String {
    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}/releases",
            axum::routing::get(move || {
                let r = releases.clone();
                async move { axum::Json(r) }
            }),
        )
        .route("/asset/{name}", axum::routing::get(|axum::extract::Path(name): axum::extract::Path<String>| async move { format!("bytes-of-{name}") }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

// ---------------------------------------------------------------- стенд

struct Harness {
    router: Router,
    state: eh_server::app::Shared,
    posts: Arc<FakePosts>,
    bot: Arc<FakeBot>,
    _dir: tempfile::TempDir,
}

impl Harness {
    async fn new(adjust: impl FnOnce(&mut ServerConfig)) -> Harness {
        let dir = tempfile::tempdir().unwrap();
        let bot = Arc::new(FakeBot { member_status: Mutex::new("member".into()), ..Default::default() });
        let bot_base = start_fake_bot(bot.clone()).await;
        let mut config = ServerConfig {
            data_dir: dir.path().to_path_buf(),
            content_root: dir.path().to_path_buf(),
            is_development: true,
            enable_development_login: true,
            enable_rate_limiting: false,
            telegram_token: Some("TEST:TOKEN".into()),
            telegram_channel: Some("@channel".into()),
            telegram_api_base: bot_base,
            owner_telegram_id: Some(777),
            update_cache_seconds: 0,
            ..ServerConfig::default()
        };
        adjust(&mut config);
        let posts = Arc::new(FakePosts::default());
        let state = eh_server::build_state(config, Some(posts.clone())).await.unwrap();
        let router = eh_server::app::build_router(state.clone());
        Harness { router, state, posts, bot, _dir: dir }
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        token: Option<&str>,
        body: Option<Value>,
        headers: &[(&str, &str)],
    ) -> (StatusCode, HashMap<String, String>, Vec<u8>) {
        let mut req = Request::builder().method(method).uri(path).header("host", "test.local");
        if let Some(t) = token {
            req = req.header("authorization", format!("Bearer {t}"));
        }
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let body = match body {
            Some(v) => {
                req = req.header("content-type", "application/json");
                Body::from(serde_json::to_vec(&v).unwrap())
            }
            None => Body::empty(),
        };
        let mut request = req.body(body).unwrap();
        request.extensions_mut().insert(ConnectInfo("127.0.0.1:5555".parse::<SocketAddr>().unwrap()));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let hdrs = response.headers().iter().map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string())).collect();
        let bytes = response.into_body().collect().await.map(|b| b.to_bytes().to_vec()).unwrap_or_default();
        (status, hdrs, bytes)
    }

    async fn json(&self, method: &str, path: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value) {
        let (s, _, b) = self.call(method, path, token, body, &[]).await;
        (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
    }

    async fn dev_login(&self, name: &str) -> String {
        let (s, start) = self.json("POST", "/api/v1/auth/dev/start", None, Some(json!({ "displayName": name }))).await;
        assert_eq!(s, StatusCode::OK, "{start}");
        let (s, done) = self.json("POST", "/api/v1/auth/dev/complete", None, Some(json!({ "requestId": start["requestId"], "code": start["code"] }))).await;
        assert_eq!(s, StatusCode::OK, "{done}");
        done["token"].as_str().unwrap().to_string()
    }

    /// Владелец: локальный пользователь с ролью Owner и его сессия.
    async fn owner_token(&self) -> String {
        let id = self.state.identity.clone();
        id.run(|s| s.bootstrap_owner("Хозяин", None)).await.unwrap();
        id.run(|s| s.create_local_development_session("Хозяин")).await.unwrap().token
    }
}

async fn login_status(h: &Harness, device: &str, rid: &str) -> Value {
    let (_, _, b) = h.call("GET", &format!("/api/v1/auth/telegram/status/{rid}"), None, None, &[("x-device-id", device)]).await;
    serde_json::from_slice::<Value>(&b).unwrap()
}

#[tokio::test]
async fn owner_multiaccount_policy_is_enforced_over_http() {
    let h = Harness::new(|c| c.step_up_privileged = false).await;
    async fn telegram_login(h: &Harness, tg: i64, device: &str, owner: Option<&str>) -> Value {
        let headers = owner.map(|owner| vec![("X-Owner-Session", owner)]).unwrap_or_default();
        let (status, _, body) = h.call("POST", "/api/v1/auth/telegram/start", None, Some(json!({"deviceId":device})), &headers).await;
        assert_eq!(status, StatusCode::OK);
        let start: Value = serde_json::from_slice(&body).unwrap();
        let rid = start["requestId"].as_str().unwrap();
        // Completing an Owner-sponsored challenge still requires this account's actual confirmation.
        assert_eq!(h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({"requestId":rid,"deviceId":device}))).await.0, StatusCode::UNAUTHORIZED);
        h.state.identity.begin_telegram_confirmation(rid, tg, None, Some("scope fixture"), None).unwrap();
        h.state.identity.confirm_telegram_login(rid, tg).unwrap();
        let (status, result) = h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({"requestId":rid,"deviceId":device}))).await;
        assert_eq!(status, StatusCode::OK);
        result
    }
    let first = telegram_login(&h, 1, "ordinary-device-0123456789", None).await;
    let second = telegram_login(&h, 2, "ordinary-device-0123456789", None).await;
    let first = first["token"].as_str().unwrap();
    let second = second["token"].as_str().unwrap();
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(first), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(second), None).await.1["canUseSeveralAccounts"], false);
    let owner = telegram_login(&h, 777, "owner-device-0123456789", None).await;
    let owner = owner["token"].as_str().unwrap();
    for (device, proof) in [("owner-device-0123456789", second), ("wrong-device-0123456789", owner), ("owner-device-0123456789", "forged-owner")] {
        assert_eq!(
            h.call("POST", "/api/v1/auth/telegram/start", None, Some(json!({"deviceId":device})), &[("X-Owner-Session", proof), ("X-Role", "Owner")]).await.0,
            StatusCode::FORBIDDEN
        );
    }
    let member = telegram_login(&h, 3, "owner-device-0123456789", Some(owner)).await;
    assert_eq!(member["user"]["canUseSeveralAccounts"], true);
    let member = member["token"].as_str().unwrap();
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(owner), None).await.0, StatusCode::OK);
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(member), None).await.1["canUseSeveralAccounts"], true);
    assert_eq!(h.json("POST", "/api/v1/auth/logout", Some(owner), None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(member), None).await.0, StatusCode::UNAUTHORIZED);
    // Another installation remains active; IP is deliberately identical in this harness.
    assert_eq!(h.json("GET", "/api/v1/auth/session", Some(second), None).await.0, StatusCode::OK);
}

// ---------------------------------------------------------------- тесты
#[tokio::test]
async fn health_catalog_and_security_headers() {
    let h = Harness::new(|_| {}).await;
    let (s, hdrs, body) = h.call("GET", "/api/v1/health", None, None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    let health: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["telegram"], true);
    assert_eq!(health["diagnostics"]["telegramPolling"]["state"], "starting");
    assert_eq!(hdrs["x-content-type-options"], "nosniff");
    assert_eq!(hdrs["x-frame-options"], "DENY");
    assert!(hdrs["content-security-policy"].contains("default-src 'none'"));
    let (s, v) = h.json("GET", "/api/v1/catalog", None, None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["resources"], json!([]));
    let (_, hdrs, _) = h.call("GET", "/api/v1/auth/session", None, None, &[]).await;
    assert_eq!(hdrs["cache-control"], "no-store");
    let (s, _) = h.json("GET", "/api/v1/resources/nope", None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn dev_login_session_favorites_logout() {
    let h = Harness::new(|_| {}).await;
    let token = h.dev_login("Тестер").await;
    let (s, me) = h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(me["displayName"], "Тестер");
    assert_eq!(me["role"], "User");
    assert_eq!(me["isBetaTester"], false);
    assert!(me["customRoles"].is_array() && me["createdAt"].is_string());

    for id in ["a-1", "b.2"] {
        let (s, _, _) = h.call("PUT", &format!("/api/v1/me/favorites/{id}"), Some(&token), None, &[]).await;
        assert_eq!(s, StatusCode::NO_CONTENT);
    }
    let (s, _, _) = h.call("PUT", "/api/v1/me/favorites/bad%20id", Some(&token), None, &[]).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, list) = h.json("GET", "/api/v1/me/favorites", Some(&token), None).await;
    assert_eq!(list.as_array().unwrap().len(), 2);
    h.call("DELETE", "/api/v1/me/favorites/a-1", Some(&token), None, &[]).await;
    let (_, list) = h.json("GET", "/api/v1/me/favorites", Some(&token), None).await;
    assert_eq!(list, json!(["b.2"]));

    let (s, _, _) = h.call("POST", "/api/v1/auth/logout", Some(&token), None, &[]).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, _) = h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = h.json("GET", "/api/v1/me/favorites", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Повторное использование кода входа не даёт сессию
    let (_, start) = h.json("POST", "/api/v1/auth/dev/start", None, Some(json!({ "displayName": "x" }))).await;
    h.json("POST", "/api/v1/auth/dev/complete", None, Some(json!({ "requestId": start["requestId"], "code": start["code"] }))).await;
    let (s, _) = h.json("POST", "/api/v1/auth/dev/complete", None, Some(json!({ "requestId": start["requestId"], "code": start["code"] }))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn dev_login_is_closed_in_production() {
    let h = Harness::new(|c| c.is_development = false).await;
    let (s, _) = h.json("POST", "/api/v1/auth/dev/start", None, Some(json!({ "displayName": "x" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn admin_requires_owner_and_audits_changes() {
    let h = Harness::new(|_| {}).await;
    let (s, _) = h.json("GET", "/admin/api/resources", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let user = h.dev_login("Обычный").await;
    let (s, v) = h.json("GET", "/admin/api/resources", Some(&user), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert_eq!(v["message"], "Требуется соответствующая роль.");
    let owner = h.owner_token().await;
    let (s, v) = h.json("GET", "/admin/api/resources", Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (s, users) = h.json("GET", "/admin/api/users", Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(users.as_array().unwrap().len() >= 2);
    let regular_id = users.as_array().unwrap().iter().find(|u| u["displayName"] == "Обычный").unwrap()["id"].as_i64().unwrap();
    let (s, v) = h.json("PUT", &format!("/admin/api/users/{regular_id}/beta"), Some(&owner), Some(json!({ "allowed": true }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["allowed"], true);
    let (_, me) = h.json("GET", "/api/v1/auth/session", Some(&user), None).await;
    assert_eq!(me["isBetaTester"], true, "бета видна сразу, без нового входа");
    let (s, v) = h.json("PUT", &format!("/admin/api/users/{regular_id}/role"), Some(&owner), Some(json!({ "role": "vip" }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(v["message"].as_str().unwrap().contains("VIP упразднена"));
    let (s, _) = h.json("PUT", "/admin/api/users/abc/role", Some(&owner), Some(json!({ "role": "User" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = h.json("PUT", &format!("/admin/api/users/{regular_id}/block"), Some(&owner), Some(json!({ "blocked": true }))).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = h.json("GET", "/api/v1/auth/session", Some(&user), None).await;
    assert_eq!(s, StatusCode::LOCKED, "блокировка закрывает сессии и возвращает явный статус");
    let (s, audit) = h.json("GET", "/admin/api/audit", Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    let actions: Vec<&str> = audit.as_array().unwrap().iter().filter_map(|e| e["action"].as_str()).collect();
    assert!(actions.contains(&"beta.access.granted") && actions.contains(&"user.blocked") && actions.contains(&"admin.put"), "{actions:?}");
}

fn ae_card(packages: Value) -> Value {
    json!({
        "title": "Adobe After Effects",
        "description": "Видеоредактор",
        "type": "program",
        "application": "after effects",
        "installationType": "installer",
        "version": "2026",
        "tags": ["video", "video", " "],
        "packages": packages,
    })
}

#[tokio::test]
async fn program_card_with_versions_publish_and_ranged_download() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    let big: Vec<u8> = (0..100u8).collect();
    {
        let mut p = h.posts.posts.lock().unwrap();
        p.insert(10, vec![("AE.part1.rar".into(), big.clone()), ("AE.part2.rar".into(), vec![9; 30])]);
        p.insert(20, vec![("Setup-2020.exe".into(), vec![5; 50])]);
        p.insert(30, vec![("Broken.part1.rar".into(), vec![1; 3]), ("Broken.part3.rar".into(), vec![1; 3])]);
    }
    let packages = json!([
        { "version": "2026", "postUrl": "https://t.me/c/123/10", "mode": "rar", "installerPath": "Adobe 2026/Set-up.exe", "detection": { "exePath": "%ProgramFiles%\\Adobe\\AfterFX.exe" } },
        { "version": "2020", "postUrl": "https://t.me/c/123/20", "mode": "exe" }
    ]);
    let (s, card) = h.json("POST", "/admin/api/resources", Some(&owner), Some(ae_card(packages))).await;
    assert_eq!(s, StatusCode::CREATED, "{card}");
    assert_eq!(card["type"], "Program");
    assert_eq!(card["application"], "After Effects");
    assert_eq!(card["installationType"], "Installer");
    assert_eq!(card["tags"], json!(["video"]));
    assert_eq!(card["slug"], "adobe-after-effects");
    assert_eq!(card["status"], "draft");
    assert_eq!(card["fileSize"], 130);
    let id = card["id"].as_str().unwrap().to_string();
    let primary_id = card["package"]["id"].as_str().unwrap().to_string();
    let extra_id = card["extraPackages"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(primary_id.len(), 8);

    // Та же программа той же версии — дубликат; другой версии — свой адрес
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(ae_card(json!([])))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["message"].as_str().unwrap().contains("уже есть"), "{v}");
    let mut other = ae_card(json!([]));
    other["version"] = json!("17.0");
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(other)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["slug"], "adobe-after-effects-17.0");

    // C#-клиент шлёт форму админки в PascalCase (JsonSerializerOptions без политики имён)
    let pascal = json!({
        "Id": "", "Slug": "", "Title": "Pascal Tool", "Description": "d", "Type": "Program", "Application": "Photoshop",
        "Version": "1.0", "Tags": ["a"], "SupportedVersions": [], "InstallationType": "Installer", "FileSize": 0,
        "IsFeatured": true, "IsFree": true, "Status": "draft", "Links": [], "PublishedAt": "0001-01-01T00:00:00", "UpdatedAt": "0001-01-01T00:00:00",
        "ExtraPackages": [],
        "Packages": [{ "Version": "1.0", "PostUrl": "https://t.me/c/123/20", "Mode": "exe", "Detection": { "UninstallDisplayName": "Pascal Tool" }, "Files": [], "Refresh": false }]
    });
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(pascal)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!((v["title"].as_str(), v["application"].as_str(), v["isFeatured"].as_bool()), (Some("Pascal Tool"), Some("Photoshop"), Some(true)));
    assert_eq!(v["package"]["postUrl"], "https://t.me/c/123/20", "{v}");
    assert_eq!(v["package"]["mode"], "exe");
    let (s, _) = h.json("DELETE", &format!("/admin/api/resources/{}", v["id"].as_str().unwrap()), Some(&owner), None).await;
    assert!(s.is_success());

    // Черновик не виден публично
    let (_, cat) = h.json("GET", "/api/v1/catalog", None, None).await;
    assert_eq!(cat["resources"], json!([]));
    let (s, v) = h.json("POST", &format!("/admin/api/resources/{id}/publish"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["status"], "published");
    assert_ne!(v["publishedAt"], "0001-01-01T00:00:00");

    let (_, cat) = h.json("GET", "/api/v1/catalog", None, None).await;
    let r = &cat["resources"][0];
    assert_eq!(r["type"], "Other", "старые клиенты получают Other");
    assert_eq!(r["kind"], "Program");
    assert_eq!(r["package"]["files"][0]["url"], format!("http://test.local/api/v1/resources/{id}/files/0"));
    assert_eq!(r["packages"].as_array().unwrap().len(), 2);
    assert_eq!(r["packages"][1]["files"][0]["url"], format!("http://test.local/api/v1/resources/{id}/packages/{extra_id}/files/0"));
    assert_eq!(r["package"]["detection"]["exePath"], "%ProgramFiles%\\Adobe\\AfterFX.exe");
    assert!(r["package"]["detection"]["uninstallName"].is_null());
    assert!(r.get("note").is_none() && r.get("source").is_none(), "служебные поля наружу не уходят");

    // Скачивание только для вошедших
    let path = format!("/api/v1/resources/{id}/files/0");
    let (s, v) = h.json("GET", &path, None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    assert_eq!(v["message"], "Войдите в аккаунт, чтобы скачивать программы.");
    let user = h.dev_login("Качальщик").await;
    let (s, hdrs, body) = h.call("GET", &path, Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, big);
    assert_eq!(hdrs["accept-ranges"], "bytes");
    assert_eq!(hdrs["x-accel-buffering"], "no");
    assert_eq!(hdrs["content-length"], "100");
    assert_eq!(hdrs["content-disposition"], "attachment; filename*=UTF-8''AE.part1.rar");
    let (s, hdrs, body) = h.call("GET", &path, Some(&user), None, &[("range", "bytes=10-29")]).await;
    assert_eq!(s, StatusCode::PARTIAL_CONTENT);
    assert_eq!(body, big[10..30].to_vec());
    assert_eq!(hdrs["content-range"], "bytes 10-29/100");
    let (_, _, body) = h.call("GET", &path, Some(&user), None, &[("range", "bytes=95-")]).await;
    assert_eq!(body, big[95..].to_vec());
    let (s, hdrs, _) = h.call("GET", &path, Some(&user), None, &[("range", "bytes=100-")]).await;
    assert_eq!(s, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(hdrs["content-range"], "bytes */100");
    let (s, _, body) = h.call("GET", &format!("/api/v1/resources/{id}/packages/{}/files/0", extra_id.to_uppercase()), Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(body, vec![5; 50]);
    for bad in ["/files/9", "/files/-1", "/files/x", "/packages/zzz/files/0"] {
        let (s, _, _) = h.call("GET", &format!("/api/v1/resources/{id}{bad}"), Some(&user), None, &[]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{bad}");
    }
    // Ошибка источника до первого байта — честный 502
    *h.posts.fail_after_first.lock().unwrap() = true;
    let (s, _, body) = h.call("GET", &path, Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::OK, "первый кусок пришёл, дальше обрыв");
    assert!(body.len() < 100, "оборванный поток не выдаётся за целый файл");
    *h.posts.fail_after_first.lock().unwrap() = false;

    // Пакет без всех частей не публикуется и не планируется
    let mut broken = ae_card(json!([{ "version": "1", "postUrl": "https://t.me/c/123/30", "mode": "rar" }]));
    broken["title"] = json!("Broken");
    let (s, b) = h.json("POST", "/admin/api/resources", Some(&owner), Some(broken.clone())).await;
    assert_eq!(s, StatusCode::CREATED);
    let bid = b["id"].as_str().unwrap();
    let (s, v) = h.json("POST", &format!("/admin/api/resources/{bid}/publish"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v["message"].as_str().unwrap().contains("Broken.part2.rar"), "{v}");
    broken["status"] = json!("scheduled");
    broken["scheduledAt"] = json!("2030-01-01T00:00:00Z");
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{bid}"), Some(&owner), Some(broken)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["message"].as_str().unwrap().starts_with("Запланировать нельзя"), "{v}");

    // Разбор поста для админки
    let (s, v) = h.json("POST", "/admin/api/telegram/resolve-post", Some(&owner), Some(json!({ "postUrl": "https://t.me/c/123/10" }))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["scenario"], "MultiVolume");
    assert_eq!(v["archives"][0]["volumes"], 2);
    let (s, _) = h.json("POST", "/admin/api/telegram/resolve-post", Some(&owner), Some(json!({ "postUrl": "https://t.me/c/123/99" }))).await;
    assert_eq!(s, StatusCode::BAD_GATEWAY);

    // Версии узнаются по Id: правка второй версии не перечитывает первую
    let (_, before) = h.json("GET", &format!("/admin/api/resources/{id}"), Some(&owner), None).await;
    let mut edit = ae_card(json!([
        { "id": primary_id, "version": "2026", "postUrl": "https://t.me/c/123/10", "mode": "rar", "installerPath": "Adobe 2026/Set-up.exe" },
        { "id": extra_id, "version": "2020", "postUrl": "https://t.me/c/123/20", "mode": "exe", "detection": { "uninstallName": "Adobe After Effects 2020" } }
    ]));
    edit["status"] = json!("published");
    let (s, after) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(edit)).await;
    assert_eq!(s, StatusCode::OK, "{after}");
    assert_eq!(after["package"]["id"], before["package"]["id"]);
    assert_eq!(after["package"]["resolvedAt"], before["package"]["resolvedAt"], "неизменённая версия не перечитана");
    assert_eq!(after["extraPackages"][0]["detection"]["uninstallName"], "Adobe After Effects 2020");
    let twice = ae_card(
        json!([{ "version": "1", "postUrl": "https://t.me/c/123/20", "mode": "exe" }, { "version": " 1 ", "postUrl": "https://t.me/c/123/20", "mode": "exe" }]),
    );
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(twice)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["message"].as_str().unwrap().contains("указана дважды"));
}

#[tokio::test]
async fn trash_duplicate_hide_and_validation() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(json!({ "title": "  ", "application": "After Effects" }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(v["message"], "Название обязательно.");
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(json!({ "title": "X", "application": "Nuke" }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(v["message"].as_str().unwrap().starts_with("Неизвестная программа"));
    let (s, v) = h
        .json(
            "POST",
            "/admin/api/resources",
            Some(&owner),
            Some(json!({ "title": "X", "application": "After Effects", "links": [{ "label": "x", "url": "http://10.0.0.1/" }] })),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    let (s, card) = h
        .json("POST", "/admin/api/resources", Some(&owner), Some(json!({ "title": "Скрипт", "application": "Photoshop", "type": "script", "note": "секрет" })))
        .await;
    assert_eq!(s, StatusCode::CREATED, "{card}");
    let id = card["id"].as_str().unwrap().to_string();
    assert_eq!(card["note"], "секрет");
    let (s, dup) = h.json("POST", &format!("/admin/api/resources/{id}/duplicate"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::CREATED);
    assert_eq!(dup["title"], "Скрипт (копия)");
    assert_eq!(dup["status"], "draft");
    let (_, hidden) = h.json("POST", &format!("/admin/api/resources/{id}/hide"), Some(&owner), None).await;
    assert_eq!(hidden["status"], "hidden");
    let (s, _) = h.json("DELETE", &format!("/admin/api/resources/{id}"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    let (_, trash) = h.json("GET", "/admin/api/trash", Some(&owner), None).await;
    let name = trash[0]["name"].as_str().unwrap().to_string();
    assert_eq!(trash[0]["title"], "Скрипт");
    let (s, v) = h.json("POST", &format!("/admin/api/trash/{name}/restore"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["id"], id.as_str());
    let (s, back) = h.json("GET", &format!("/admin/api/resources/{id}"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(back["note"], "секрет", "корзина хранит карточку целиком");
}

#[tokio::test]
async fn local_upload_publish_and_public_download() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    // multipart вручную: один файл
    let boundary = "XBOUNDARY";
    let content = b"plugin-bytes-123";
    let mut body =
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"Plugin.zxp\"\r\nContent-Type: application/octet-stream\r\n\r\n")
            .into_bytes();
    body.extend_from_slice(content);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    let mut req = Request::builder()
        .method("POST")
        .uri("/admin/api/files/upload")
        .header("host", "test.local")
        .header("authorization", format!("Bearer {owner}"))
        .header("content-type", format!("multipart/form-data; boundary={boundary}"))
        .body(Body::from(body))
        .unwrap();
    req.extensions_mut().insert(ConnectInfo("127.0.0.1:1".parse::<SocketAddr>().unwrap()));
    let res = h.router.clone().oneshot(req).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let up: Value = serde_json::from_slice(&res.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(up["sizeBytes"], 16);
    assert_eq!(up["sha256"].as_str().unwrap().len(), 64);
    let card = json!({ "title": "Plugin", "application": "After Effects", "type": "Plugin", "status": "published", "source": { "kind": "LOCAL", "localPath": up["localPath"], "fileName": "Plugin.zxp" } });
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(card)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["status"], "published");
    assert_eq!(v["source"]["kind"], "local");
    let id = v["id"].as_str().unwrap();
    // Без сессии файл не отдаётся: сервер не анонимное зеркало
    let (s, _, _) = h.call("GET", &format!("/api/v1/resources/{id}/download"), None, None, &[]).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let user = h.dev_login("Скачивающий").await;
    let (s, hdrs, bytes) = h.call("GET", &format!("/api/v1/resources/{id}/download"), Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(bytes, content);
    assert_eq!(hdrs["content-disposition"], "attachment; filename*=UTF-8''Plugin.zxp");
    let (s, v) = h.json("POST", "/admin/api/sources/hash", Some(&owner), Some(json!({ "kind": "local", "localPath": up["localPath"] }))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["sha256"], up["sha256"]);
    // Путь за пределы папки файлов не читается
    let (s, _) = h.json("POST", "/admin/api/sources/hash", Some(&owner), Some(json!({ "kind": "local", "localPath": "../identity.db" }))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    // Фильтры каталога
    let (_, f) = h.json("GET", "/api/v1/resources?query=plug&type=plugin", None, None).await;
    assert_eq!(f["resources"].as_array().unwrap().len(), 1);
    let (_, f) = h.json("GET", "/api/v1/resources?application=Photoshop", None, None).await;
    assert_eq!(f["resources"].as_array().unwrap().len(), 0);
}

/// Полный вход через Telegram: Start → «Да» → завершение тем же устройством.
#[tokio::test]
async fn telegram_login_flow_with_device_binding() {
    let h = Harness::new(|_| {}).await;
    let bot = eh_server::telegram::bot::BotService::new(h.state.config.clone(), h.state.identity.clone(), h.state.catalog.clone(), h.state.telegram.clone());
    let device = "device-0123456789abcdef";
    let (s, v) = h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "без устройства вход не начинается: {v}");
    let (s, start) = h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({ "deviceId": device, "deviceLabel": "Мой ПК" }))).await;
    assert_eq!(s, StatusCode::OK);
    let rid = start["requestId"].as_str().unwrap().to_string();
    assert_eq!(rid.len(), 32);

    assert_eq!(login_status(&h, "device-0123456789abcdef", &rid).await["status"], "waiting");
    assert_eq!(login_status(&h, "other-device-0123456789", &rid).await["status"], "expired", "чужое устройство ничего не узнаёт");

    let update = |text: &str| eh_server::telegram::bot_api::TgUpdate {
        update_id: 1,
        message: Some(eh_server::telegram::bot_api::TgMessage {
            message_id: 1,
            chat: Some(eh_server::telegram::bot_api::TgChat { id: 555, ..Default::default() }),
            from: Some(eh_server::telegram::bot_api::TgUser {
                id: 555, username: Some("ivan".into()), first_name: Some("Иван".into()), ..Default::default()
            }),
            text: Some(text.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let callback = |data: String| eh_server::telegram::bot_api::TgUpdate {
        update_id: 2,
        callback_query: Some(eh_server::telegram::bot_api::TgCallbackQuery {
            id: "cb".into(),
            from: Some(eh_server::telegram::bot_api::TgUser { id: 555, username: Some("ivan".into()), ..Default::default() }),
            data: Some(data),
            message: Some(eh_server::telegram::bot_api::TgMessage {
                chat: Some(eh_server::telegram::bot_api::TgChat { id: 555, ..Default::default() }),
                ..Default::default()
            }),
        }),
        ..Default::default()
    };
    // Первый запуск: сначала выбор языка, запрос входа едет в кнопках выбора
    *h.bot.member_status.lock().unwrap() = "left".into();
    bot.handle_update(&update(&format!("/start {rid}"))).await;
    let picker = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(picker["text"].as_str().unwrap().contains("Choose"), "{picker}");
    assert_eq!(picker["reply_markup"]["inline_keyboard"][0][0]["callback_data"], format!("lang:ru:{rid}"));
    assert_eq!(picker["reply_markup"]["inline_keyboard"][0][1]["callback_data"], format!("lang:en:{rid}"));
    assert_eq!(login_status(&h, "device-0123456789abcdef", &rid).await["status"], "waiting");
    // Выбор русского продолжает вход. Не подписан — бот просит подписаться, вход не продвигается
    bot.handle_update(&callback(format!("lang:ru:{rid}"))).await;
    let last = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(last["text"].as_str().unwrap().contains("подпишитесь"), "{last}");
    assert_eq!(last["reply_markup"]["inline_keyboard"][0][0]["url"], "https://t.me/channel");
    assert_eq!(login_status(&h, "device-0123456789abcdef", &rid).await["status"], "waiting");
    assert_eq!(h.state.identity.get_bot_language(555).unwrap().as_deref(), Some("ru"), "язык сохранён в базе");

    *h.bot.member_status.lock().unwrap() = "member".into();
    bot.handle_update(&update(&format!("/start {rid}"))).await;
    let ask = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(ask["text"].as_str().unwrap().contains("Вход в Editor Helper"), "{ask}");
    assert!(ask["text"].as_str().unwrap().contains("«Мой ПК»"));
    assert_eq!(login_status(&h, "device-0123456789abcdef", &rid).await["status"], "confirm");

    bot.handle_update(&callback(format!("login:yes:{rid}"))).await;
    assert_eq!(login_status(&h, "device-0123456789abcdef", &rid).await["status"], "confirmed");

    // Завершить может только устройство, которое начало вход
    let (s, _) = h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({ "requestId": rid, "deviceId": "other-device-0123456789" }))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, session) =
        h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({ "requestId": rid, "deviceId": device, "deviceLabel": "Мой ПК" }))).await;
    assert_eq!(s, StatusCode::OK, "{session}");
    assert_eq!(session["user"]["displayName"], "@ivan");
    assert_eq!(session["user"]["telegramId"], 555);
    let (s, _) = h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({ "requestId": rid, "deviceId": device }))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "запрос одноразовый");

    // Второе устройство: аккаунт уже привязан — вход отклоняется без кнопки «Да»
    let (_, start2) =
        h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({ "deviceId": "second-device-0123456789", "deviceLabel": "Ноутбук" }))).await;
    let rid2 = start2["requestId"].as_str().unwrap().to_string();
    bot.handle_update(&update(&format!("/start {rid2}"))).await;
    let denied = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(denied["text"].as_str().unwrap().contains("Вход не выполнен") && denied["text"].as_str().unwrap().contains("Аккаунт привязан к"), "{denied}");
    assert!(denied["text"].as_str().unwrap().contains("«Мой ПК»"));
    let st = login_status(&h, "second-device-0123456789", &rid2).await;
    assert_eq!(st["status"], "declined");
    assert_eq!(st["reason"], "device_mismatch");

    // Сам пользователь устройство не отвязывает: ни экраном «Мои устройства», ни старыми кнопками
    let token = session["token"].as_str().unwrap().to_string();
    let user_id = session["user"]["id"].as_i64().unwrap();
    bot.handle_update(&callback("mydev".into())).await;
    let screen = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(screen["text"].as_str().unwrap().contains("555"), "на экране Telegram ID для поддержки: {screen}");
    let buttons = screen["reply_markup"]["inline_keyboard"].to_string();
    assert!(!buttons.contains("mydevask") && !buttons.contains("mydevunbind"), "кнопки отвязки нет: {buttons}");
    for old in ["mydevask", "mydevunbind:0123456789abcdef", "mydevcancel:0123456789abcdef"] {
        bot.handle_update(&callback(old.into())).await;
        assert!(h.state.identity.get_device(user_id).unwrap().is_some(), "{old} не отвязывает");
    }
    let (s, _) = h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
    assert_eq!(s, StatusCode::OK, "сессия жива");
    // И через API без прав владельца тоже нет
    let path = format!("/admin/api/users/{user_id}/unbind-device");
    let (s, _) = h.json("POST", &path, Some(&token), Some(json!({}))).await;
    assert!(s == StatusCode::FORBIDDEN || s == StatusCode::UNAUTHORIZED, "{s}");
    assert!(h.state.identity.get_device(user_id).unwrap().is_some());

    // Владелец отвязывает: сессии закрыты, аккаунт и Telegram ID на месте, событие в журнале
    let owner = h.owner_token().await;
    let (s, v) = h.json("POST", &path, Some(&owner), Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert!(h.state.identity.get_device(user_id).unwrap().is_none());
    let (s, _) = h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "отвязка закрывает сессии");
    let user = h.state.identity.find_user("555").unwrap().expect("аккаунт остался");
    assert_eq!(user.id, user_id);
    assert!(!user.is_blocked);
    assert!(h.state.identity.list_audit().unwrap().iter().any(|e| e.action == "device.unbound.by_owner" && e.target.as_deref() == Some(&user_id.to_string())));
    let (s, _) = h.json("POST", &path, Some(&owner), Some(json!({}))).await;
    assert_ne!(s, StatusCode::OK, "повторно отвязывать нечего");

    // После отвязки новое устройство входит
    let (_, start3) =
        h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({ "deviceId": "second-device-0123456789", "deviceLabel": "Ноутбук" }))).await;
    let rid3 = start3["requestId"].as_str().unwrap().to_string();
    bot.handle_update(&update(&format!("/start {rid3}"))).await;
    assert_eq!(login_status(&h, "second-device-0123456789", &rid3).await["status"], "confirm");
}

/// Владелец на новом устройстве: «Да» недостаточно, нужно выбрать число из окна приложения.
#[tokio::test]
async fn owner_first_device_needs_number() {
    let h = Harness::new(|_| {}).await;
    let bot = eh_server::telegram::bot::BotService::new(h.state.config.clone(), h.state.identity.clone(), h.state.catalog.clone(), h.state.telegram.clone());
    let device = "owner-device-0123456789";
    let (_, start) = h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({ "deviceId": device }))).await;
    let rid = start["requestId"].as_str().unwrap().to_string();
    let msg = eh_server::telegram::bot_api::TgUpdate {
        update_id: 1,
        message: Some(eh_server::telegram::bot_api::TgMessage {
            chat: Some(eh_server::telegram::bot_api::TgChat { id: 777, ..Default::default() }),
            from: Some(eh_server::telegram::bot_api::TgUser { id: 777, ..Default::default() }),
            text: Some(format!("/start {rid}")),
            ..Default::default()
        }),
        ..Default::default()
    };
    let press = |data: String| eh_server::telegram::bot_api::TgUpdate {
        update_id: 3,
        callback_query: Some(eh_server::telegram::bot_api::TgCallbackQuery {
            id: "l".into(),
            from: Some(eh_server::telegram::bot_api::TgUser { id: 777, ..Default::default() }),
            data: Some(data),
            message: Some(eh_server::telegram::bot_api::TgMessage {
                chat: Some(eh_server::telegram::bot_api::TgChat { id: 777, ..Default::default() }),
                ..Default::default()
            }),
        }),
        ..Default::default()
    };
    bot.handle_update(&msg).await;
    // Первый запуск — выбор языка; английский продолжает вход уже по-английски
    bot.handle_update(&press(format!("lang:en:{rid}"))).await;
    let choice = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(choice["text"].as_str().unwrap().contains("First sign-in to this account"), "{choice}");
    assert!(!choice["text"].as_str().unwrap().contains("Первый вход"), "{choice}");
    let (_, _, b) = h.call("GET", &format!("/api/v1/auth/telegram/status/{rid}"), None, None, &[("x-device-id", device)]).await;
    let st: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(st["status"], "number");
    let number = st["number"].as_i64().unwrap();
    let buttons: Vec<String> = choice["reply_markup"]["inline_keyboard"].as_array().unwrap()[..2]
        .iter()
        .flat_map(|r| r.as_array().unwrap().iter().map(|b| b["callback_data"].as_str().unwrap().to_string()))
        .collect();
    assert_eq!(buttons.len(), 6);
    assert!(buttons.iter().any(|d| d.ends_with(&format!(":{number}"))), "правильное число среди вариантов");
    let cb = eh_server::telegram::bot_api::TgUpdate {
        update_id: 2,
        callback_query: Some(eh_server::telegram::bot_api::TgCallbackQuery {
            id: "c".into(),
            from: Some(eh_server::telegram::bot_api::TgUser { id: 777, ..Default::default() }),
            data: Some(format!("login:num:{rid}:{number}")),
            message: Some(eh_server::telegram::bot_api::TgMessage {
                chat: Some(eh_server::telegram::bot_api::TgChat { id: 777, ..Default::default() }),
                ..Default::default()
            }),
        }),
        ..Default::default()
    };
    bot.handle_update(&cb).await;
    let (s, session) =
        h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({ "requestId": rid, "deviceId": device, "deviceLabel": "Главный" }))).await;
    assert_eq!(s, StatusCode::OK, "{session}");
    assert_eq!(session["user"]["role"], "Owner");
    // Владельцу приходит оповещение о входе с кнопкой «закрыть все сессии»
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let sent = h.bot.sent.lock().unwrap().clone();
    assert!(sent
        .iter()
        .any(|m| m["text"].as_str().unwrap_or("").starts_with("🔐 Вход в админку")
            && m["reply_markup"]["inline_keyboard"][0][0]["callback_data"] == "ownerpanic"));

    // Меню по-английски; в «Настройках» язык переключается обратно, выбор в базе
    bot.handle_update(&press("menu".into())).await;
    let menu = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    let kb = menu["reply_markup"]["inline_keyboard"].to_string();
    assert!(kb.contains("My account") && kb.contains("Settings") && !kb.contains("Мой аккаунт"), "{kb}");
    bot.handle_update(&press("settings".into())).await;
    let screen = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(screen["text"].as_str().unwrap().contains("English"), "{screen}");
    assert!(screen["reply_markup"]["inline_keyboard"].to_string().contains("setlang:ru"));
    bot.handle_update(&press("setlang:ru".into())).await;
    let screen = h.bot.sent.lock().unwrap().last().cloned().unwrap();
    assert!(screen["text"].as_str().unwrap().contains("Настройки"), "{screen}");
    assert_eq!(h.state.identity.get_bot_language(777).unwrap().as_deref(), Some("ru"));
    // Неизвестный язык не сохраняется
    bot.handle_update(&press("setlang:de".into())).await;
    assert_eq!(h.state.identity.get_bot_language(777).unwrap().as_deref(), Some("ru"));
    assert!(h.state.identity.set_bot_language(777, "de").is_err());
}

#[tokio::test]
async fn updates_respect_beta_access() {
    let rel = |tag: &str, pre: bool| {
        let name = format!("EditorHelper-Setup-{}.exe", tag.trim_start_matches('v'));
        json!({ "tag_name": tag, "name": tag, "body": "notes", "prerelease": pre, "draft": false, "published_at": "2026-11-15T10:00:00Z",
                "assets": [ { "name": name, "url": "", "size": 5 }, { "name": format!("{name}.sha256"), "url": "", "size": 1 }, { "name": format!("{name}.sig"), "url": "", "size": 1 } ] })
    };
    let mut releases = json!([rel("v0.5.3", false), rel("v0.5.4", false)]);
    let gh = start_fake_github(releases.clone()).await;
    for r in releases.as_array_mut().unwrap() {
        for a in r["assets"].as_array_mut().unwrap() {
            let name = a["name"].as_str().unwrap().to_string();
            a["url"] = json!(format!("{gh}/asset/{name}"));
        }
    }
    let gh = start_fake_github(releases).await;
    let h = Harness::new(|c| {
        c.github_api_base = gh.clone();
        c.stable_repository = "owner/stable".into();
        c.beta_repository = "owner/beta".into();
    })
    .await;
    let (s, _) = h.json("GET", "/api/v1/updates/check", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let user = h.dev_login("u").await;
    let (s, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&user), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["stable"]["tag"], "v0.5.4");
    assert_eq!(v["stable"]["installerName"], "EditorHelper-Setup-0.5.4.exe");
    assert!(v["beta"].is_null(), "без права бета не видна");
    let (s, _) = h.json("GET", "/api/v1/updates/download?channel=beta&tag=v0.5.4", Some(&user), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, body) = h.call("GET", "/api/v1/updates/download?channel=stable&tag=V0.5.4.sha256", Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(String::from_utf8(body).unwrap(), "bytes-of-EditorHelper-Setup-0.5.4.exe.sha256");
    let (s, _) = h.json("GET", "/api/v1/updates/download?channel=stable&tag=v9.9.9", Some(&user), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = h.json("GET", "/api/v1/updates/download?channel=nightly&tag=v0.5.4", Some(&user), None).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
}

#[tokio::test]
async fn rate_and_body_limits() {
    let h = Harness::new(|c| {
        c.enable_rate_limiting = true;
        c.rate_limit_per_minute = 3;
    })
    .await;
    for _ in 0..3 {
        let (s, _) = h.json("GET", "/api/v1/catalog", None, None).await;
        assert_eq!(s, StatusCode::OK);
    }
    let (s, hdrs, body) = h.call("GET", "/api/v1/catalog", None, None, &[]).await;
    assert_eq!(s, StatusCode::TOO_MANY_REQUESTS);
    assert!(hdrs.contains_key("retry-after"));
    assert!(String::from_utf8(body).unwrap().contains("Слишком много запросов"));
    // Другой тип маршрута считается отдельно: вход не страдает от каталога
    let (s, _) = h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({ "deviceId": "device-0123456789abcdef" }))).await;
    assert_eq!(s, StatusCode::OK);
    // JSON больше 256 КБ отбивается
    let huge = json!({ "displayName": "x".repeat(300 * 1024) });
    let (s, _) = h.json("POST", "/api/v1/auth/dev/start", None, Some(huge)).await;
    assert_eq!(s, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn admin_network_restriction_hides_admin() {
    let h = Harness::new(|c| c.admin_allowed_networks = vec!["10.0.0.0/8".into()]).await;
    let owner = h.owner_token().await;
    let (s, _) = h.json("GET", "/admin/api/resources", Some(&owner), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "с чужого адреса админки как будто нет");
    let (s, _) = h.json("GET", "/api/v1/catalog", None, None).await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn scheduled_publication() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    h.posts.posts.lock().unwrap().insert(5, vec![("Tool.exe".into(), vec![1; 10])]);
    let card = json!({ "title": "Tool", "application": "Photoshop", "type": "Program", "status": "scheduled", "scheduledAt": "2020-01-01T00:00:00Z",
                       "packages": [{ "postUrl": "https://t.me/c/1/5" }] });
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(card)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    assert_eq!(v["status"], "scheduled");
    let published = eh_server::api::scheduled::publish_due(&h.state, chrono::Utc::now()).await.unwrap();
    assert_eq!(published, 1);
    let (_, cat) = h.json("GET", "/api/v1/catalog", None, None).await;
    assert_eq!(cat["resources"][0]["publishedAt"], "2020-01-01T00:00:00Z");
}

// ---------------------------------------------------------------- импорт постов

fn put_post(h: &Harness, id: i32, text: &str, files: &[(&str, usize)]) {
    h.posts.posts.lock().unwrap().insert(id, files.iter().map(|(n, len)| (n.to_string(), vec![7u8; *len])).collect());
    h.posts.texts.lock().unwrap().insert(id, text.to_string());
}

/// Замена строки UTF-16 в бинарнике на строку не длиннее, хвост — нули (как пустое место).
fn patch_utf16(data: &mut [u8], old: &str, new: &str) {
    let o: Vec<u8> = old.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    let mut n: Vec<u8> = new.encode_utf16().flat_map(|c| c.to_le_bytes()).collect();
    assert!(n.len() <= o.len());
    n.resize(o.len(), 0);
    let i = data.windows(o.len()).position(|w| w == o.as_slice()).unwrap_or_else(|| panic!("нет «{old}»"));
    data[i..i + o.len()].copy_from_slice(&n);
}

#[tokio::test]
async fn installer_metadata_names_repack_author() {
    // Настоящий PE с подменёнными сведениями о версии — как SFX-оболочка сборщика
    let Ok(mut sfx) = std::fs::read(r"C:\Windows\System32\cmd.exe") else {
        eprintln!("SKIP: нет cmd.exe");
        return;
    };
    let plain = sfx.clone();
    patch_utf16(&mut sfx, "Microsoft Corporation", "KpoJIuK");
    patch_utf16(&mut sfx, "© Microsoft Corporation. All rights reserved.", "© KpoJIuK");
    patch_utf16(&mut sfx, "Windows Command Processor", "SFX module");
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    h.posts.posts.lock().unwrap().insert(301, vec![("Adobe_Photoshop_2024_x64.exe".into(), sfx)]);
    h.posts.texts.lock().unwrap().insert(301, "Adobe Photoshop 2024".into());
    h.posts.posts.lock().unwrap().insert(302, vec![("Tool_Setup_3.1.exe".into(), plain)]);
    h.posts.texts.lock().unwrap().insert(302, "Tool 3.1".into());

    // Предпросмотр: пост не называет автора, установщик называет
    let (s, a) = h.json("POST", "/admin/api/telegram/analyze-post", Some(&owner), Some(json!({ "postUrl": post(301) }))).await;
    assert_eq!(s, StatusCode::OK, "{a}");
    assert_eq!(a["buildLabel"], "RePack by KpoJIuK", "{a}");
    assert_eq!(a["installerMeta"]["company"], "KpoJIuK");

    let (s, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": [post(301), post(302)] }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = v["results"].as_array().unwrap();
    assert_eq!(r[0]["build"], "RePack by KpoJIuK", "{v}");
    // Обычный установщик производителя: тип не придумывается
    assert_eq!(r[1]["build"], "Сборка неизвестного происхождения", "{v}");
    let (_, card) = h.json("GET", &format!("/admin/api/resources/{}", r[0]["cardId"].as_str().unwrap()), Some(&owner), None).await;
    let p = &card["package"];
    assert_eq!(p["installerMeta"]["copyright"], "© KpoJIuK", "{p}");
    assert!(p["build"]["evidence"].as_array().unwrap().iter().any(|e| e.as_str().unwrap().contains("метаданные установщика")), "{p}");

    // Повторный импорт: сведения не читаются заново и ничего не меняется
    let (_, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": [post(301)] }))).await;
    assert_eq!(v["results"][0]["action"], "unchanged", "{v}");
    // Отдельная проверка уже заведённых версий
    let (s, pr) = h.json("POST", &format!("/admin/api/resources/{}/installer-meta", r[0]["cardId"].as_str().unwrap()), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK, "{pr}");
    assert_eq!(pr["packages"][0]["result"], "сведения уже есть", "{pr}");

    // Параметры запуска установщика: владелец задаёт, сервер проверяет и отдаёт клиентам
    let tool = r[1]["cardId"].as_str().unwrap().to_string();
    let (_, card) = h.json("GET", &format!("/admin/api/resources/{tool}"), Some(&owner), None).await;
    let p = &card["package"];
    let edit = |args: &str| {
        json!({ "title": card["title"], "description": "Проверка параметров", "type": card["type"], "application": card["application"],
                "version": card["version"], "installationType": card["installationType"],
                "packages": [{ "id": p["id"], "version": p["version"], "postUrl": p["postUrl"], "mode": p["mode"],
                               "installerPath": p["installerPath"], "detection": p["detection"], "installerArgs": args, "pending": false }] })
    };
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{tool}"), Some(&owner), Some(edit("/S & del *"))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "символы оболочки не принимаются: {v}");
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{tool}"), Some(&owner), Some(edit(" https://dl.example.org/setupfiles "))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["package"]["installerArgs"], "https://dl.example.org/setupfiles");
    let (s, v) = h.json("POST", &format!("/admin/api/resources/{tool}/publish"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, public) = h.json("GET", &format!("/api/v1/resources/{tool}"), None, None).await;
    assert_eq!(public["packages"][0]["installerArgs"], "https://dl.example.org/setupfiles", "{public}");
    // Пустая строка убирает параметры
    let (_, v) = h.json("PUT", &format!("/admin/api/resources/{tool}"), Some(&owner), Some(edit(""))).await;
    assert!(v["package"].get("installerArgs").is_none(), "{v}");
}
fn post(id: i32) -> String {
    format!("https://t.me/c/1/{id}")
}

/// Нужная программа: у карточки — «Приложение» и «Поддерживаемые версии», у версии — своя
/// (Sapphire PS требует Photoshop, OFX — ничего). Сервер хранит, проверяет и отдаёт клиентам.
#[tokio::test]
async fn package_host_is_stored_validated_and_public() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    h.posts.posts.lock().unwrap().insert(401, vec![("Sapphire_PS.exe".into(), b"MZ plugin".to_vec())]);
    let card = |host: Option<&str>, app: &str| {
        let mut p = json!({ "postUrl": post(401), "mode": "auto", "pending": false });
        if let Some(h) = host {
            p["host"] = json!(h);
        }
        json!({ "title": "Sapphire", "description": "Плагины", "type": "Plugin", "application": app, "version": "2025",
                "installationType": "Installer", "supportedVersions": ["2022–2025"], "packages": [p] })
    };
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(card(Some("Photoshop"), "After Effects"))).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    assert_eq!(v["package"]["host"], "Photoshop", "{v}");
    // Неизвестная программа — ошибка, а не молчаливое «как у карточки»
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(card(Some("Nuke"), "After Effects"))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v}");
    // «none» — не нужна; пустая строка — как у карточки
    let (_, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(card(Some("none"), "After Effects"))).await;
    assert_eq!(v["package"]["host"], "none", "{v}");
    let (s, v) = h.json("POST", &format!("/admin/api/resources/{id}/publish"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, public) = h.json("GET", &format!("/api/v1/resources/{id}"), None, None).await;
    assert_eq!(public["packages"][0]["host"], "none", "{public}");
    assert_eq!(public["supportedVersions"][0], "2022–2025", "{public}");
    let (_, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(card(Some(""), "After Effects"))).await;
    assert!(v["package"].get("host").is_none(), "{v}");
    // Без поля в форме (старый клиент) — прежнее значение остаётся
    let (_, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(card(Some("Photoshop"), "After Effects"))).await;
    assert_eq!(v["package"]["host"], "Photoshop");
    // Форма передаёт Id версии — так сервер узнаёт её и переносит то, чего форма не знает
    let mut old_form = card(None, "After Effects");
    old_form["packages"][0]["id"] = v["package"]["id"].clone();
    let (_, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(old_form)).await;
    assert_eq!(v["package"]["host"], "Photoshop", "{v}");
    // Новые программы в «Приложении»
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{id}"), Some(&owner), Some(card(None, "DaVinci Resolve"))).await;
    assert_eq!((s, v["application"].as_str()), (StatusCode::OK, Some("DaVinci Resolve")), "{v}");
}

#[tokio::test]
async fn telegram_import_groups_builds_and_keeps_manual_edits() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    put_post(
        &h,
        101,
        "🔥 Adobe After Effects 2024 v24.1 — RePack by KpoJIuK\nМонтаж, анимация и композитинг для видео.",
        &[("AE2024.part1.rar", 30), ("AE2024.part2.rar", 20)],
    );
    h.posts.photos.lock().unwrap().insert(101, vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3]);
    put_post(&h, 102, "Adobe After Effects 2024 — RePack by m0nkrus", &[("AE_2024_m0nkrus.exe", 40)]);
    put_post(&h, 103, "Adobe After Effects 2020 — официальный установщик", &[("Set-up.exe", 25)]);
    put_post(&h, 104, "Everything 1.4 Portable", &[("Everything.zip", 12)]);
    put_post(&h, 105, "Saber — плагин для After Effects 2022-2024", &[("Saber.aex", 9)]);
    put_post(&h, 106, "Сборка мечты", &[("photo.jpg.exe", 5)]);
    put_post(&h, 107, "Rename — панель для After Effects", &[("Rename.jsx", 3)]);
    let urls: Vec<String> = (101..=107).map(post).chain([post(999), "https://example.com/x".into()]).collect();
    let (s, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": urls }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = v["results"].as_array().unwrap();
    assert_eq!(r.len(), 9);
    assert_eq!((v["created"].as_u64(), v["failed"].as_u64()), (Some(7), Some(2)), "{v}");

    // Три сборки After Effects — одна карточка, три отдельные версии
    let ae = r[0]["cardId"].as_str().unwrap().to_string();
    assert_eq!(r[0]["cardCreated"], true);
    assert_eq!(r[0]["cardTitle"], "Adobe After Effects");
    assert_eq!((r[0]["build"].as_str(), r[0]["version"].as_str(), r[0]["method"].as_str()), (Some("RePack by KpoJIuK"), Some("2024"), Some("installer")));
    assert!(r[0]["review"].as_array().unwrap().iter().any(|x| x.as_str().unwrap().contains("Путь к установщику")), "{}", r[0]);
    assert_eq!((r[1]["cardId"].as_str(), r[1]["cardCreated"].as_bool()), (Some(ae.as_str()), Some(false)));
    assert_eq!(r[1]["build"], "RePack by m0nkrus");
    assert_eq!(r[1]["version"], "2024", "та же версия — другая сборка");
    assert_eq!((r[2]["cardId"].as_str(), r[2]["version"].as_str(), r[2]["build"].as_str()), (Some(ae.as_str()), Some("2020"), Some("Официальная версия")));
    assert_eq!((r[3]["cardTitle"].as_str(), r[3]["method"].as_str()), (Some("Everything"), Some("portable")));
    assert_eq!((r[4]["cardTitle"].as_str(), r[4]["method"].as_str()), (Some("Saber"), Some("copy")));
    assert_eq!(r[5]["method"], "manual");
    assert!(r[5]["review"][0].as_str().unwrap().contains("заблокирована"), "{}", r[5]);
    assert_eq!(r[6]["method"], "copy");
    assert_eq!((r[7]["ok"].as_bool(), r[7]["error"].as_str()), (Some(false), Some("Пост не найден.")));
    assert_eq!(r[8]["ok"], false);

    let (_, card) = h.json("GET", &format!("/admin/api/resources/{ae}"), Some(&owner), None).await;
    assert_eq!(card["status"], "draft", "импорт ничего не публикует");
    assert_eq!(card["type"], "Program");
    assert!(card["banner"]["localPath"].as_str().unwrap().starts_with("banners/"), "обложка из поста");
    let mut all = vec![card["package"].clone()];
    all.extend(card["extraPackages"].as_array().unwrap().iter().cloned());
    assert_eq!(all.len(), 3);
    assert!(all.iter().all(|p| p["pending"] == true));
    assert_eq!(all[0]["build"]["author"], "KpoJIuK");
    assert_eq!(all[1]["installerPath"], "AE_2024_m0nkrus.exe");
    assert_eq!(all[0]["detection"]["uninstallName"], "Adobe After Effects 2024");
    assert_eq!((all[0]["detection"]["minVersion"].as_str(), all[0]["detection"]["maxVersion"].as_str()), (Some("24.0"), Some("25.0")));
    let (_, saber) = h.json("GET", &format!("/admin/api/resources/{}", r[4]["cardId"].as_str().unwrap()), Some(&owner), None).await;
    assert_eq!((saber["type"].as_str(), saber["package"]["target"]["kind"].as_str()), (Some("Plugin"), Some("aePlugins")));
    assert_eq!(saber["package"]["target"]["versions"], json!(["2022", "2024"]));

    // Ни одна версия не проверена — публикации нет
    let (s, v) = h.json("POST", &format!("/admin/api/resources/{ae}/publish"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert!(v["message"].as_str().unwrap().contains("не проверена"), "{v}");

    // Владелец исправляет автора и путь установщика первой сборки и отмечает её проверенной
    let mut packages: Vec<Value> = all
        .iter()
        .map(|p| json!({ "id": p["id"], "version": p["version"], "postUrl": p["postUrl"], "mode": p["mode"], "installerPath": p["installerPath"], "detection": p["detection"] }))
        .collect();
    packages[0]["buildAuthor"] = json!("Krolik");
    packages[0]["installerPath"] = json!("AE 2024/Set-up.exe");
    packages[0]["pending"] = json!(false);
    let edit = json!({ "title": card["title"], "description": card["description"], "type": card["type"], "application": card["application"], "version": card["version"],
                       "installationType": card["installationType"], "packages": packages });
    let (s, saved) = h.json("PUT", &format!("/admin/api/resources/{ae}"), Some(&owner), Some(edit)).await;
    assert_eq!(s, StatusCode::OK, "{saved}");
    let first = &saved["package"];
    assert_eq!(
        (first["build"]["author"].as_str(), first["installerPath"].as_str().map(|p| p.replace('\\', "/")), first["pending"].as_bool()),
        (Some("Krolik"), Some("AE 2024/Set-up.exe".to_string()), None)
    );
    let locked: Vec<&str> = first["locked"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert!(locked.contains(&"build") && locked.contains(&"installer"), "{locked:?}");
    assert!(!locked.contains(&"version") && !locked.contains(&"detection"), "неизменённое не фиксируется: {locked:?}");
    assert!(!first["review"].as_array().map(|a| a.iter().any(|x| x["field"] == "installer")).unwrap_or(false), "исправленное снято с проверки");
    assert_eq!(saved["extraPackages"][0]["pending"], true, "остальные версии по-прежнему не проверены");

    // Повторный импорт: ручное не перезаписано, неизменённый пост — без изменений
    let (_, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": [post(101), post(102)] }))).await;
    assert_eq!(v["results"][0]["action"], "unchanged", "{v}");
    assert_eq!(v["results"][0]["build"], "RePack by Krolik");
    assert_eq!(v["results"][1]["action"], "unchanged");
    // Пост изменился (новые файлы): версия обновлена и снова ждёт проверки, ручные поля целы
    put_post(&h, 101, "Adobe After Effects 2024 v24.2 — RePack by KpoJIuK", &[("AE2024b.part1.rar", 31), ("AE2024b.part2.rar", 21)]);
    let (_, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": [post(101)] }))).await;
    assert_eq!(v["results"][0]["action"], "updated");
    let (_, card) = h.json("GET", &format!("/admin/api/resources/{ae}"), Some(&owner), None).await;
    assert_eq!(
        (card["package"]["build"]["author"].as_str(), card["package"]["installerPath"].as_str().map(|p| p.replace('\\', "/"))),
        (Some("Krolik"), Some("AE 2024/Set-up.exe".to_string()))
    );
    assert_eq!(card["package"]["pending"], true);
    assert_eq!(card["package"]["files"][0]["name"], "AE2024b.part1.rar");
    assert_eq!(card["extraPackages"].as_array().unwrap().len(), 2, "повторный импорт не плодит версии");

    // Проверенной остаётся только официальная 2020: публикуется лишь она
    let mut packages: Vec<Value> = [&card["package"], &card["extraPackages"][0], &card["extraPackages"][1]]
        .iter()
        .map(|p| json!({ "id": p["id"], "version": p["version"], "postUrl": p["postUrl"], "mode": p["mode"], "installerPath": p["installerPath"], "detection": p["detection"] }))
        .collect();
    packages[2]["pending"] = json!(false);
    let edit = json!({ "title": card["title"], "description": card["description"], "type": card["type"], "application": card["application"], "version": card["version"],
                       "installationType": card["installationType"], "packages": packages, "status": "published" });
    let (s, v) = h.json("PUT", &format!("/admin/api/resources/{ae}"), Some(&owner), Some(edit)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let (_, cat) = h.json("GET", "/api/v1/catalog", None, None).await;
    let public = cat["resources"].as_array().unwrap().iter().find(|x| x["id"] == ae.as_str()).unwrap().clone();
    assert_eq!(public["packages"].as_array().unwrap().len(), 1, "непроверенные сборки скрыты");
    assert_eq!(public["package"]["version"], "2020");
    assert_eq!(public["package"]["build"]["kind"], "official");
    let user = h.dev_login("Пользователь").await;
    let hidden = card["package"]["id"].as_str().unwrap();
    let (s, _, _) = h.call("GET", &format!("/api/v1/resources/{ae}/packages/{hidden}/files/0"), Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "непроверенную версию скачать нельзя");
    let (s, _, body) = h.call("GET", &format!("/api/v1/resources/{ae}/files/0"), Some(&user), None, &[]).await;
    assert_eq!((s, body.len()), (StatusCode::OK, 25), "основная публичная — проверенная 2020");

    // Разбор поста без сохранения
    let (s, a) = h.json("POST", "/admin/api/telegram/analyze-post", Some(&owner), Some(json!({ "postUrl": post(102) }))).await;
    assert_eq!(s, StatusCode::OK, "{a}");
    assert_eq!((a["buildLabel"].as_str(), a["recipe"]["method"].as_str()), (Some("RePack by m0nkrus"), Some("installer")));
    // Импорт только для владельца
    let (s, _) = h.json("POST", "/admin/api/telegram/import", Some(&user), Some(json!({ "posts": [post(101)] }))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn import_keeps_legacy_fields_marks_duplicates_and_guesses_application() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    // Версия, заведённая вручную до автоопределения (как на боевом сервере)
    put_post(&h, 13, "Adobe After Effects 2020", &[("Adobe After Effects 2020.exe", 40)]);
    let legacy = eh_server::storage::ResourceRecord {
        id: "ae".into(),
        slug: "ae".into(),
        title: "Adobe After Effects".into(),
        kind: "Program".into(),
        application: "After Effects".into(),
        status: "published".into(),
        package: Some(eh_server::storage::InstallPackage {
            id: "p13".into(),
            version: Some("2020 (ручная)".into()),
            post_url: post(13),
            installer_path: Some("Adobe After Effects 2020.exe".into()),
            detection: eh_server::storage::InstallDetection {
                exe_path: Some(r"%ProgramFiles%\Adobe\Adobe After Effects 2020\Support Files\AfterFX.exe".into()),
                ..Default::default()
            },
            files: vec![PackageFile {
                name: "Adobe After Effects 2020.exe".into(),
                size_bytes: 40,
                message_id: 13,
                chat_id: Some("c:1".into()),
                document_id: 1000,
                sha256: None,
            }],
            ..Default::default()
        }),
        ..Default::default()
    };
    h.state.catalog.upsert(legacy).await.unwrap();
    put_post(&h, 27, "Adobe Photoshop 2026", &[("PS2026.part1.rar", 10), ("PS2026.part2.rar", 5)]);
    put_post(&h, 28, "Adobe Photoshop 2026", &[("PS2026.part1.rar", 10), ("PS2026.part2.rar", 5)]);
    put_post(&h, 31, "", &[("HandBrake-1.11.2-x86_64-Win_GUI.exe", 7)]);
    let (s, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": [post(13), post(27), post(28), post(31)] }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let r = v["results"].as_array().unwrap();

    let (_, ae) = h.json("GET", "/admin/api/resources/ae", Some(&owner), None).await;
    let p = &ae["package"];
    assert_eq!(p["version"], "2020 (ручная)", "ручная версия не перезаписана");
    assert!(p["detection"]["exePath"].as_str().unwrap().contains("AfterFX.exe"), "ручная проверка установки на месте: {p}");
    let locked: Vec<&str> = p["locked"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    assert!(locked.contains(&"version") && locked.contains(&"installer") && locked.contains(&"detection"), "{locked:?}");
    assert_eq!(p["pending"], Value::Null, "файлы те же — опубликованная версия осталась проверенной");
    assert_eq!(p["build"]["kind"], "unknown");

    let ps = r[1]["cardId"].as_str().unwrap();
    assert_eq!(r[2]["cardId"].as_str(), Some(ps), "одна карточка Photoshop");
    let (_, card) = h.json("GET", &format!("/admin/api/resources/{ps}"), Some(&owner), None).await;
    assert_eq!(card["application"], "Photoshop", "программа — по названию продукта");
    assert!(card["extraPackages"][0]["review"].as_array().unwrap().iter().any(|x| x["field"] == "duplicate"), "повтор поста отмечен");

    assert_eq!(r[3]["cardTitle"], "HandBrake");
    assert_eq!(r[3]["version"], "1.11.2");
    let (_, hb) = h.json("GET", &format!("/admin/api/resources/{}", r[3]["cardId"].as_str().unwrap()), Some(&owner), None).await;
    assert_eq!(hb["package"]["build"]["arch"], "x64");
    assert_eq!(hb["package"]["detection"]["uninstallName"], "HandBrake 1.11.2");
    assert!(hb["package"]["review"].as_array().unwrap().iter().any(|x| x["field"] == "application"), "программа не угадана — на проверку");
}

#[tokio::test]
async fn covers_are_generated_once_and_manual_covers_are_kept() {
    let h = Harness::new(|_| {}).await;
    let owner = h.owner_token().await;
    // Импорт без картинки в посте: обложка в едином стиле создаётся сразу
    put_post(&h, 41, "Topaz Photo AI 4.0.4", &[("Topaz.Photo.AI.v4.0.4.exe", 9)]);
    let (_, v) = h.json("POST", "/admin/api/telegram/import", Some(&owner), Some(json!({ "posts": [post(41)] }))).await;
    let id = v["results"][0]["cardId"].as_str().unwrap().to_string();
    let (_, card) = h.json("GET", &format!("/admin/api/resources/{id}"), Some(&owner), None).await;
    assert_eq!(card["banner"]["generated"], true, "{}", card["banner"]);
    let path = card["banner"]["localPath"].as_str().unwrap().to_string();
    assert!(path.ends_with(".jpg"));
    let file = h.state.sources.local_files_root().join(&path);
    let first = std::fs::read(&file).unwrap();
    assert!(first.starts_with(&[0xFF, 0xD8]));

    // Карточка со своей обложкой (как After Effects) и карточка без обложки
    let manual = json!({ "title": "Adobe After Effects", "description": "x", "type": "Program", "application": "After Effects" });
    let (_, ae) = h.json("POST", "/admin/api/resources", Some(&owner), Some(manual)).await;
    let ae_id = ae["id"].as_str().unwrap().to_string();
    let mut ae_record = h.state.catalog.find(&ae_id).await.unwrap().unwrap();
    let png = [0x89u8, b'P', b'N', b'G', 1, 2, 3];
    eh_server::api::covers::store_banner(&h.state, &mut ae_record, "ae.png", &png, false).await.unwrap();
    h.state.catalog.upsert(ae_record).await.unwrap();
    let bare = json!({ "title": "HandBrake 1.11.2", "description": "x", "type": "Program", "application": "After Effects" });
    let (_, hb) = h.json("POST", "/admin/api/resources", Some(&owner), Some(bare)).await;
    let hb_id = hb["id"].as_str().unwrap().to_string();

    let (s, v) = h.json("POST", "/admin/api/covers/fill-missing", Some(&owner), Some(json!({}))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let created: Vec<&str> = v["created"].as_array().unwrap().iter().map(|x| x.as_str().unwrap()).collect();
    assert!(created.contains(&"HandBrake 1.11.2") && created.contains(&"Topaz Photo AI"), "{v}");
    assert_eq!(v["kept"], json!(["Adobe After Effects"]), "своя обложка не тронута");
    let ae_after = h.state.catalog.find(&ae_id).await.unwrap().unwrap();
    assert_eq!(std::fs::read(h.state.sources.local_files_root().join(ae_after.banner.unwrap().local_path.unwrap())).unwrap(), png);
    // Повторный запуск — тот же файл, без дубликатов
    assert_eq!(std::fs::read(&file).unwrap(), first, "обложка детерминирована");
    let banners: Vec<_> = std::fs::read_dir(h.state.sources.local_files_root().join("banners")).unwrap().collect();
    assert_eq!(banners.len(), 3);
    // Статус и прочее не изменились, обложка отдаётся публично
    let hb_after = h.state.catalog.find(&hb_id).await.unwrap().unwrap();
    assert_eq!(hb_after.status, "draft");
    let (s, hdrs, body) = h.call("GET", &format!("/admin/api/resources/{hb_id}/banner"), Some(&owner), None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert!(body.starts_with(&[0xFF, 0xD8]), "{hdrs:?}");
    // Чужую (свою) обложку генерация не заменяет без force
    let (s, _) = h.json("POST", &format!("/admin/api/resources/{ae_id}/generate-cover"), Some(&owner), None).await;
    assert_eq!(s, StatusCode::CONFLICT);
}

// ---------------------------------------------------------------- глобальный откат

/// GitHub с релизами беты и настоящими файлами сумм: сервер берёт SHA-256 из релиза сам.
async fn rollout_github(tags: &[&str]) -> (String, HashMap<String, String>) {
    let mut sums = HashMap::new();
    let mut list = vec![];
    for tag in tags {
        let name = format!("EditorHelper-Setup-{}.exe", tag.trim_start_matches('v'));
        let sha = format!("{:0>64}", hex_of(tag));
        sums.insert(format!("{name}.sha256"), format!("{sha}  {name}"));
        list.push(json!({ "tag_name": tag, "name": tag, "body": "", "prerelease": true, "draft": false, "published_at": "2026-11-20T10:00:00Z",
            "assets": [ { "name": name, "url": "", "size": 5 }, { "name": format!("{name}.sha256"), "url": "", "size": 80 }, { "name": format!("{name}.sig"), "url": "", "size": 88 } ] }));
    }
    let bodies = sums.clone();
    let releases = Arc::new(Mutex::new(json!(list)));
    let r2 = releases.clone();
    let app = Router::new()
        .route(
            "/repos/{owner}/{repo}/releases",
            axum::routing::get(move || {
                let r = r2.lock().unwrap().clone();
                async move { axum::Json(r) }
            }),
        )
        .route(
            "/asset/{name}",
            axum::routing::get(move |axum::extract::Path(name): axum::extract::Path<String>| {
                let b = bodies.get(&name).cloned().unwrap_or_else(|| format!("bytes-of-{name}"));
                async move { b }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let base = format!("http://{addr}");
    // Ссылки на файлы: адрес фейка известен только после запуска
    for r in releases.lock().unwrap().as_array_mut().unwrap() {
        for a in r["assets"].as_array_mut().unwrap() {
            let name = a["name"].as_str().unwrap().to_string();
            a["url"] = json!(format!("{base}/asset/{name}"));
        }
    }
    (base, sums.into_iter().map(|(k, v)| (k, v.split_whitespace().next().unwrap().to_string())).collect())
}

fn hex_of(s: &str) -> String {
    s.bytes().map(|b| format!("{:x}", b % 16)).collect()
}

struct RolloutStand {
    h: Harness,
    public_key: String,
    sums: HashMap<String, String>,
    _keydir: tempfile::TempDir,
}

async fn rollout_stand(tags: &[&str]) -> RolloutStand {
    let keydir = tempfile::tempdir().unwrap();
    let key = eh_shared::update_signature::generate_key();
    let pem = eh_shared::update_signature::private_key_to_pem(&key).unwrap();
    let public_key = eh_shared::update_signature::public_key_to_pem(key.verifying_key()).unwrap();
    let key_path = keydir.path().join("policy.pem");
    std::fs::write(&key_path, pem).unwrap();
    let (gh, sums) = rollout_github(tags).await;
    let h = Harness::new(|c| {
        c.github_api_base = gh.clone();
        c.stable_repository = "owner/stable".into();
        c.beta_repository = "owner/beta".into();
        c.policy_key_file = Some(key_path.clone());
        c.trust_any_policy_key = true;
    })
    .await;
    RolloutStand { h, public_key, sums, _keydir: keydir }
}

impl RolloutStand {
    async fn beta_user(&self, name: &str, owner: &str) -> (String, i64) {
        let token = self.h.dev_login(name).await;
        let (_, me) = self.h.json("GET", "/api/v1/auth/session", Some(&token), None).await;
        let id = me["id"].as_i64().unwrap();
        let (s, v) = self.h.json("PUT", &format!("/admin/api/users/{id}/beta"), Some(owner), Some(json!({ "allowed": true }))).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        (token, id)
    }

    async fn policy(&self, token: &str) -> eh_shared::update_policy::SignedPolicy {
        let (s, v) = self.h.json("GET", "/api/v1/updates/policy?channel=beta", Some(token), None).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        serde_json::from_value(v).unwrap()
    }

    fn accept(&self, signed: &eh_shared::update_policy::SignedPolicy, current: &str, user: i64) -> eh_shared::update_policy::Accepted {
        let ctx = eh_shared::update_policy::ClientContext {
            current_version: current,
            channel: "beta",
            user_id: Some(user),
            now: chrono::Utc::now().timestamp(),
            last_seq: None,
            done_orders: &[],
            floor: eh_shared::update_policy::ROLLBACK_FLOOR,
        };
        eh_shared::update_policy::accept([self.public_key.as_str()], signed, &ctx).unwrap()
    }
}

/// Глобальный откат от начала до конца: подготовка, подтверждение, подписанная команда
/// клиенту, сервер перестаёт раздавать плохую версию, статистика и отмена.
#[tokio::test]
async fn global_rollback_end_to_end() {
    use eh_shared::update_policy::Decision;
    let st = rollout_stand(&["v0.6.0-beta.10", "v0.6.0-beta.11", "v0.6.0-beta.12"]).await;
    let h = &st.h;
    let owner = h.owner_token().await;
    let (user, uid) = st.beta_user("Бета", &owner).await;

    let (_, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&user), None).await;
    assert_eq!(v["beta"]["release"]["tag"], "v0.6.0-beta.12");
    let a = st.accept(&st.policy(&user).await, "0.6.0-beta.12", uid);
    assert_eq!(a.decision, Decision::Nothing);

    // Подготовка: без причины нельзя, цель ниже пола нельзя
    let (s, _) = h.json("POST", "/admin/api/updates/beta/rollback/prepare", Some(&owner), Some(json!({ "targetTag": "v0.6.0-beta.11" }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, _) = h.json("POST", "/admin/api/updates/beta/rollback/prepare", Some(&owner), Some(json!({ "targetTag": "v0.5.3", "reason": "x" }))).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let (s, order) =
        h.json("POST", "/admin/api/updates/beta/rollback/prepare", Some(&owner), Some(json!({ "targetTag": "v0.6.0-beta.11", "reason": "вход падает" }))).await;
    assert_eq!(s, StatusCode::OK, "{order}");
    assert_eq!(order["installerSha256"], st.sums["EditorHelper-Setup-0.6.0-beta.11.exe.sha256"].as_str(), "сумма из релиза, а не из формы");
    assert_eq!(order["affected"], json!(["0.6.0-beta.12"]));
    // Подготовленный откат клиентам ещё не виден
    assert_eq!(st.accept(&st.policy(&user).await, "0.6.0-beta.12", uid).decision, Decision::Nothing);

    // Запуск для всех — только с точным подтверждением версией
    let (s, _) = h.json("POST", "/admin/api/updates/beta/rollback/all", Some(&owner), Some(json!({ "confirm": "да" }))).await;
    assert_eq!(s, StatusCode::CONFLICT);
    let (s, v) = h.json("POST", "/admin/api/updates/beta/rollback/all", Some(&owner), Some(json!({ "confirm": "0.6.0-beta.11" }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(h.bot.sent.lock().unwrap().iter().any(|m| m["text"].as_str().unwrap_or("").contains("глобальный откат")), "владелец узнаёт об откате в Telegram");

    let a = st.accept(&st.policy(&user).await, "0.6.0-beta.12", uid);
    let Decision::Rollback(o) = a.decision else { panic!("ожидалась команда отката") };
    assert_eq!((o.target_version.as_str(), o.installer_name.as_str()), ("0.6.0-beta.11", "EditorHelper-Setup-0.6.0-beta.11.exe"));
    // Клиент на целевой или более старой версии ничего не делает
    assert_eq!(st.accept(&st.policy(&user).await, "0.6.0-beta.11", uid).decision, Decision::Nothing);
    assert_eq!(st.accept(&st.policy(&user).await, "0.6.0-beta.10", uid).decision, Decision::Nothing);

    // Сервер больше не предлагает и не отдаёт версии выше цели: нет петли «откат — обновление»
    let (_, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&user), None).await;
    assert_eq!(v["beta"]["release"]["tag"], "v0.6.0-beta.11");
    let (s, _) = h.json("GET", "/api/v1/updates/download?channel=beta&tag=v0.6.0-beta.12", Some(&user), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = h.call("GET", "/api/v1/updates/download?channel=beta&tag=v0.6.0-beta.11", Some(&user), None, &[]).await;
    assert_eq!(s, StatusCode::OK, "цель отката скачивается");

    // Отчёт клиента и статистика
    let rep =
        json!({ "channel": "beta", "orderId": o.id, "kind": "rollback", "fromVersion": "0.6.0-beta.12", "toVersion": "0.6.0-beta.11", "status": "succeeded" });
    let (s, _, _) = h.call("POST", "/api/v1/updates/report", Some(&user), Some(rep), &[]).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (s, ov) = h.json("GET", "/admin/api/updates", Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK, "{ov}");
    assert_eq!(ov["channels"]["beta"]["stats"][o.id.as_str()]["succeeded"], 1);
    assert_eq!(ov["channels"]["beta"]["offered"], "v0.6.0-beta.11");
    assert!(ov["history"].as_array().unwrap().iter().any(|e| e["action"] == "rollback.all"));
    // Админские изменения попадают и в общий аудит
    let (_, audit) = h.json("GET", "/admin/api/audit", Some(&owner), None).await;
    assert!(audit.to_string().contains("/admin/api/updates/beta/rollback/all"), "{audit}");

    // Отмена: команда исчезает, уже откатившиеся остаются, плохая версия снова предлагается
    let (s, _) = h.json("POST", "/admin/api/updates/beta/rollback/cancel", Some(&owner), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(st.accept(&st.policy(&user).await, "0.6.0-beta.12", uid).decision, Decision::Nothing);
    let (_, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&user), None).await;
    assert_eq!(v["beta"]["release"]["tag"], "v0.6.0-beta.12");

    // Проблемная версия не предлагается и не скачивается; пауза останавливает раздачу
    let (s, _) =
        h.json("POST", "/admin/api/updates/beta/block", Some(&owner), Some(json!({ "version": "0.6.0-beta.12", "blocked": true, "reason": "падает" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&user), None).await;
    assert_eq!(v["beta"]["release"]["tag"], "v0.6.0-beta.11");
    let (s, _) = h.json("GET", "/api/v1/updates/download?channel=beta&tag=v0.6.0-beta.12", Some(&user), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    assert!(st.accept(&st.policy(&user).await, "0.6.0-beta.12", uid).current_blocked);
    let (s, _) = h.json("POST", "/admin/api/updates/beta/pause", Some(&owner), Some(json!({ "paused": true, "reason": "проверка" }))).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&user), None).await;
    assert!(v["beta"]["release"].is_null(), "{v}");
}

/// Тестовый откат: команду получает только выбранный аккаунт, политика подписана на него.
#[tokio::test]
async fn test_rollback_reaches_only_chosen_accounts() {
    use eh_shared::update_policy::Decision;
    let st = rollout_stand(&["v0.6.0-beta.11", "v0.6.0-beta.12"]).await;
    let h = &st.h;
    let owner = h.owner_token().await;
    let (tester, tid) = st.beta_user("Тестер", &owner).await;
    let (other, oid) = st.beta_user("Другой", &owner).await;
    let (s, _) = h.json("POST", "/admin/api/updates/beta/rollback/test", Some(&owner), Some(json!({ "userIds": [tid] }))).await;
    assert_eq!(s, StatusCode::CONFLICT, "без подготовки не запускается");
    h.json("POST", "/admin/api/updates/beta/rollback/prepare", Some(&owner), Some(json!({ "targetTag": "v0.6.0-beta.11", "reason": "тест" }))).await;
    let (s, v) = h.json("POST", "/admin/api/updates/beta/rollback/test", Some(&owner), Some(json!({ "userIds": [tid] }))).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let mine = st.accept(&st.policy(&tester).await, "0.6.0-beta.12", tid);
    assert!(matches!(mine.decision, Decision::Rollback(ref o) if o.test));
    assert_eq!(mine.policy.audience, Some(tid));
    assert_eq!(st.accept(&st.policy(&other).await, "0.6.0-beta.12", oid).decision, Decision::Nothing);
    // Чужая персональная политика не подходит другому аккаунту (пересылка не работает)
    let stolen = st.policy(&tester).await;
    let ctx = eh_shared::update_policy::ClientContext {
        current_version: "0.6.0-beta.12",
        channel: "beta",
        user_id: Some(oid),
        now: chrono::Utc::now().timestamp(),
        last_seq: None,
        done_orders: &[],
        floor: eh_shared::update_policy::ROLLBACK_FLOOR,
    };
    assert_eq!(eh_shared::update_policy::accept([st.public_key.as_str()], &stolen, &ctx).unwrap_err(), eh_shared::update_policy::PolicyError::WrongAudience);
    let (_, v) = h.json("GET", "/api/v1/updates/check?channel=beta", Some(&other), None).await;
    assert_eq!(v["beta"]["release"]["tag"], "v0.6.0-beta.12", "остальным раздача не меняется");
}

/// Сценарий G: обычный пользователь не может ни увидеть, ни запустить откат, даже зная
/// весь API и подделывая заголовки.
#[tokio::test]
async fn redteam_user_cannot_control_rollout() {
    let st = rollout_stand(&["v0.6.0-beta.11", "v0.6.0-beta.12"]).await;
    let h = &st.h;
    let owner = h.owner_token().await;
    let (user, _) = st.beta_user("Злоумышленник", &owner).await;
    let attempts: [(&str, &str, Value); 9] = [
        ("GET", "/admin/api/updates", Value::Null),
        ("POST", "/admin/api/updates/stable/installer-check", Value::Null),
        ("POST", "/admin/api/updates/beta/pause", json!({ "paused": true })),
        ("POST", "/admin/api/updates/beta/block", json!({ "version": "0.6.0-beta.12", "blocked": true })),
        ("POST", "/admin/api/updates/beta/stable", json!({ "version": "0.6.0-beta.11" })),
        ("POST", "/admin/api/updates/beta/rollback/prepare", json!({ "targetTag": "v0.6.0-beta.11", "reason": "x" })),
        ("POST", "/admin/api/updates/beta/rollback/test", json!({ "userIds": [1] })),
        ("POST", "/admin/api/updates/beta/rollback/all", json!({ "confirm": "0.6.0-beta.11" })),
        ("POST", "/admin/api/updates/beta/rollback/cancel", Value::Null),
    ];
    for (method, path, body) in attempts.iter() {
        let b = (!body.is_null()).then(|| body.clone());
        let (s, _) = h.json(method, path, Some(&user), b.clone()).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {path} обычным пользователем");
        let (s, _) = h.json(method, path, None, b.clone()).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{method} {path} без входа");
        // Поддельные заголовки «роли» и статичный токен ничего не дают
        let (s, _, _) = h.call(method, path, Some(&user), b, &[("x-admin-token", "guess"), ("x-role", "Owner"), ("x-forwarded-for", "127.0.0.1")]).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{method} {path} с поддельными заголовками");
    }
    let (_, ov) = h.json("GET", "/admin/api/updates", Some(&owner), None).await;
    assert!(ov["history"].as_array().unwrap().is_empty(), "ни одно действие не прошло: {ov}");
    // Политика без входа не выдаётся, отчёт без входа не принимается
    let (s, _) = h.json("GET", "/api/v1/updates/policy?channel=beta", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = h.json("POST", "/api/v1/updates/report", None, Some(json!({}))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Мусор в отчёте отклоняется; управляющие символы и длинные строки обрезаются
    let bad = json!({ "channel": "beta", "kind": "rm -rf", "fromVersion": "1.0.0", "toVersion": "0.9.0", "status": "succeeded" });
    let (s, _) = h.json("POST", "/api/v1/updates/report", Some(&user), Some(bad)).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let noisy = json!({ "channel": "beta", "orderId": "rb-1\n<script>", "kind": "update", "fromVersion": "0.6.0-beta.11", "toVersion": "0.6.0-beta.12",
        "status": "failed", "error": format!("a\u{0}b\r\n{}", "x".repeat(5000)) });
    let (s, _, _) = h.call("POST", "/api/v1/updates/report", Some(&user), Some(noisy), &[]).await;
    assert_eq!(s, StatusCode::NO_CONTENT);
    let (_, ov) = h.json("GET", "/admin/api/updates", Some(&owner), None).await;
    let err = &ov["channels"]["beta"]["errors"][0];
    assert!(err["orderId"].is_null(), "id команды с мусором не сохраняется: {err}");
    let text = err["error"].as_str().unwrap();
    assert!(text.chars().count() <= 300 && !text.contains('\u{0}') && !text.contains('\n'), "{text}");
    // Пользователь без беты получает только stable-политику, даже если просит бету
    let plain = h.dev_login("Обычный").await;
    let (s, v) = h.json("GET", "/api/v1/updates/policy?channel=beta", Some(&plain), None).await;
    assert_eq!(s, StatusCode::OK);
    assert!(v["payload"].as_str().unwrap().contains("\"channel\":\"stable\""), "{v}");
}

#[tokio::test]
async fn rollback_needs_policy_key() {
    // Ключа нет: раздача управляется (пауза), но откат не запускается
    let (gh, _) = rollout_github(&["v0.6.0-beta.11", "v0.6.0-beta.12"]).await;
    let h = Harness::new(|c| {
        c.github_api_base = gh.clone();
        c.stable_repository = "owner/stable".into();
        c.beta_repository = "owner/beta".into();
    })
    .await;
    let owner = h.owner_token().await;
    let (s, v) = h.json("POST", "/admin/api/updates/beta/rollback/prepare", Some(&owner), Some(json!({ "targetTag": "v0.6.0-beta.11", "reason": "x" }))).await;
    assert_eq!(s, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    let (s, _) = h.json("POST", "/admin/api/updates/beta/pause", Some(&owner), Some(json!({ "paused": true }))).await;
    assert_eq!(s, StatusCode::OK);
    let user = h.dev_login("u").await;
    let (s, _) = h.json("GET", "/api/v1/updates/policy?channel=stable", Some(&user), None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "без ключа подписанной политики нет");
}

/// Сценарий C: обычный пользователь не назначает себе роль и не трогает чужие данные.
#[tokio::test]
async fn redteam_user_cannot_escalate() {
    let h = Harness::new(|_| {}).await;
    let _owner = h.owner_token().await;
    let user = h.dev_login("Пользователь").await;
    let (_, me) = h.json("GET", "/api/v1/auth/session", Some(&user), None).await;
    let id = me["id"].as_i64().unwrap();
    for (path, body) in [
        (format!("/admin/api/users/{id}/role"), json!({ "role": "Owner" })),
        (format!("/admin/api/users/{id}/beta"), json!({ "allowed": true })),
        (format!("/admin/api/users/1/block"), json!({ "blocked": true })),
    ] {
        let (s, _) = h.json("PUT", &path, Some(&user), Some(body)).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{path}");
    }
    let (_, me) = h.json("GET", "/api/v1/auth/session", Some(&user), None).await;
    assert_eq!((me["role"].as_str(), me["isBetaTester"].as_bool()), (Some("User"), Some(false)), "роль и бета не изменились");
    // Лишние поля в запросе входа не дают роль (сервер берёт роль только из базы)
    let (_, start) = h.json("POST", "/api/v1/auth/dev/start", None, Some(json!({ "displayName": "x", "role": "Owner", "isBetaTester": true }))).await;
    let (_, done) =
        h.json("POST", "/api/v1/auth/dev/complete", None, Some(json!({ "requestId": start["requestId"], "code": start["code"], "role": "Owner" }))).await;
    assert_eq!(done["user"]["role"], "User");
    // Аудит и пользователи — только владельцу
    let (s, _) = h.json("GET", "/admin/api/audit", Some(&user), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _) = h.json("GET", "/admin/api/users", Some(&user), None).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
}

/// Сценарий D: поддельное подтверждение Telegram. Завершить вход без подтверждения ботом,
/// подобрать requestId или выдать себя за другое устройство нельзя.
#[tokio::test]
async fn redteam_forged_telegram_login() {
    let h = Harness::new(|c| c.is_development = false).await;
    let device = "attacker-device-0123456789";
    // Выдуманный или не подтверждённый в Telegram запрос сессию не даёт
    let (s, _) = h.json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({ "requestId": "0".repeat(32), "deviceId": device }))).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (_, start) = h.json("POST", "/api/v1/auth/telegram/start", None, Some(json!({ "deviceId": device }))).await;
    let rid = start["requestId"].as_str().unwrap();
    let (s, _) = h
        .json("POST", "/api/v1/auth/telegram/complete", None, Some(json!({ "requestId": rid, "deviceId": device, "telegramId": 777, "confirmed": true })))
        .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED, "клиент не может сам объявить вход подтверждённым");
    // Вход для разработки и статичный токен закрыты в боевом режиме
    let (s, _) = h.json("POST", "/api/v1/auth/dev/start", None, Some(json!({ "displayName": "x" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = h.json("POST", "/api/v1/auth/dev/bootstrap-owner", None, Some(json!({ "displayName": "x" }))).await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _, _) = h.call("GET", "/admin/api/resources", None, None, &[("x-admin-token", "anything")]).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    // Случайные токены не принимаются
    for t in ["", "null", "Bearer", &"A".repeat(44), "' OR 1=1 --"] {
        let (s, _) = h.json("GET", "/api/v1/auth/session", Some(t), None).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED, "{t:?}");
    }
}

/// Сценарий H: ошибки и публичные ответы не раскрывают внутренности.
#[tokio::test]
async fn redteam_no_leaks_in_public_answers() {
    let h = Harness::new(|_| {}).await;
    let (_, _, body) = h.call("GET", "/api/v1/health", None, None, &[]).await;
    let text = String::from_utf8(body).unwrap();
    assert!(!text.contains("TEST:TOKEN") && !text.contains("channel"), "{text}");
    // Битый JSON — 400 без трассировки и путей
    let (s, _, body) = h.call("POST", "/api/v1/auth/telegram/start", None, None, &[("content-type", "application/json")]).await;
    let text = String::from_utf8(body).unwrap_or_default();
    assert!(s.is_client_error() && !text.contains("src\\") && !text.contains("src/") && !text.contains("panicked"), "{s} {text}");
    // Обход каталога через id ресурса
    for id in ["..%2F..%2Fidentity.db", "%2e%2e%2fsecrets.json", "..\\admin-token.txt"] {
        let (s, _, body) = h.call("GET", &format!("/api/v1/resources/{id}/banner"), None, None, &[]).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{id}");
        assert!(body.len() < 200);
    }
    // Публичный каталог не отдаёт служебные поля карточек
    let owner = h.owner_token().await;
    let card = json!({ "title": "Черновик", "application": "After Effects", "type": "Plugin", "status": "draft", "note": "секретная заметка" });
    let (s, v) = h.json("POST", "/admin/api/resources", Some(&owner), Some(card)).await;
    assert_eq!(s, StatusCode::CREATED, "{v}");
    let id = v["id"].as_str().unwrap().to_string();
    let (_, _, body) = h.call("GET", "/api/v1/catalog", None, None, &[]).await;
    let text = String::from_utf8(body).unwrap();
    assert!(!text.contains("Черновик") && !text.contains("секретная заметка"), "черновики не видны: {text}");
    let (s, _) = h.json("GET", &format!("/api/v1/resources/{id}"), None, None).await;
    assert_eq!(s, StatusCode::NOT_FOUND, "черновик не открывается и по id");
    let (s, _) = h.json("GET", &format!("/api/v1/resources/{id}/download"), None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

/// Бот не отвечает на команды в группах: данные пользователя не уходят посторонним.
#[tokio::test]
async fn redteam_bot_ignores_group_chats() {
    let h = Harness::new(|_| {}).await;
    let bot = eh_server::telegram::bot::BotService::new(h.state.config.clone(), h.state.identity.clone(), h.state.catalog.clone(), h.state.telegram.clone());
    let group = |text: &str| eh_server::telegram::bot_api::TgUpdate {
        update_id: 1,
        message: Some(eh_server::telegram::bot_api::TgMessage {
            message_id: 1,
            chat: Some(eh_server::telegram::bot_api::TgChat { id: -100500, kind: "supergroup".into(), ..Default::default() }),
            from: Some(eh_server::telegram::bot_api::TgUser { id: 777, ..Default::default() }),
            text: Some(text.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    for cmd in ["/start", "/userinfo", "/find 1", "/devices", "/role list"] {
        bot.handle_update(&group(cmd)).await;
    }
    assert!(h.bot.sent.lock().unwrap().is_empty(), "в группу ничего не отправлено: {:?}", h.bot.sent.lock().unwrap());
}

/// Откат сервера: прежняя версия открывает базу, в которую новая уже добавила столбцы и
/// таблицы (миграции только добавляют). Сессии и вход продолжают работать.
#[tokio::test]
async fn older_server_accepts_newer_additive_schema() {
    let dir = tempfile::tempdir().unwrap();
    let config = || ServerConfig {
        data_dir: dir.path().to_path_buf(),
        content_root: dir.path().to_path_buf(),
        is_development: true,
        enable_development_login: true,
        enable_rate_limiting: false,
        ..ServerConfig::default()
    };
    let state = eh_server::build_state(config(), Some(Arc::new(FakePosts::default()))).await.unwrap();
    let login = state.identity.run(|s| s.create_local_development_session("Пользователь")).await.unwrap();
    drop(state);
    // «Новая версия» дописала свою схему
    {
        let c = rusqlite::Connection::open(dir.path().join("identity.db")).unwrap();
        c.execute_batch(
            "ALTER TABLE users ADD COLUMN future_flag INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE sessions ADD COLUMN future_note TEXT NULL;
             CREATE TABLE IF NOT EXISTS future_things(id INTEGER PRIMARY KEY, value TEXT);",
        )
        .unwrap();
    }
    let state = eh_server::build_state(config(), Some(Arc::new(FakePosts::default()))).await.unwrap();
    let token = login.token.clone();
    let session = state.identity.run(move |s| s.authenticate(&token)).await.unwrap();
    assert_eq!(session.map(|s| s.user.display_name), Some("Пользователь".to_string()), "старая сессия жива");
    let fresh = state.identity.run(|s| s.create_local_development_session("Новый")).await.unwrap();
    assert!(!fresh.token.is_empty(), "новый вход работает");
}
