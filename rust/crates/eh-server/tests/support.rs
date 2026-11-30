//! The retired ticket system must never be reactivated by an old button or deep link.
use axum::{
    body::Body,
    extract::{Path, State},
    http::{Request, StatusCode},
    routing::post,
    Json, Router,
};
use eh_server::{
    config::ServerConfig,
    telegram::{bot::BotService, bot_api::TgUpdate},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

struct Fixture {
    _dir: tempfile::TempDir,
    state: eh_server::app::Shared,
    bot: Arc<BotService>,
    sent: Arc<Mutex<Vec<(String, Value)>>>,
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("support.db"), b"historical support archive - do not open or migrate").unwrap();
        let sent = Arc::new(Mutex::new(vec![]));
        async fn handle(State(sent): State<Arc<Mutex<Vec<(String, Value)>>>>, Path(method): Path<String>, Json(payload): Json<Value>) -> Json<Value> {
            sent.lock().unwrap().push((method.clone(), payload));
            Json(json!({ "ok": true, "result": { "message_id": 1, "chat": { "id": 77, "type": "private" } } }))
        }
        let app = Router::new().route("/botTEST:TOKEN/{method}", post(handle)).with_state(sent.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = ServerConfig {
            data_dir: dir.path().into(),
            content_root: dir.path().into(),
            telegram_token: Some("TEST:TOKEN".into()),
            telegram_api_base: base,
            custom_emoji: "off".into(),
            stable_repository: "owner/app".into(),
            is_development: true,
            enable_rate_limiting: false,
            ..Default::default()
        };
        let state = eh_server::build_state(config, None).await.unwrap();
        let bot = BotService::new(state.config.clone(), state.identity.clone(), state.catalog.clone(), state.telegram.clone());
        Self { _dir: dir, state, bot, sent }
    }
    async fn message(&self, text: &str) {
        let update: TgUpdate = serde_json::from_value(
            json!({ "update_id": 1, "message": { "message_id": 1, "chat": { "id": 77, "type": "private" }, "from": { "id": 77 }, "text": text } }),
        )
        .unwrap();
        self.bot.handle_update(&update).await;
    }
    /// Новый человек сначала выбирает язык бота — без этого /start показывает только выбор
    async fn choose_russian(&self) {
        let update: TgUpdate = serde_json::from_value(
            json!({ "update_id": 4, "callback_query": { "id": "lang", "data": "lang:ru", "from": { "id": 77 }, "message": { "message_id": 1, "chat": { "id": 77, "type": "private" } } } }),
        )
        .unwrap();
        self.bot.handle_update(&update).await;
    }
}

#[tokio::test]
async fn start_and_old_support_actions_only_offer_the_direct_contact() {
    let f = Fixture::new().await;
    f.choose_russian().await;
    for text in ["/start", "/support", "/help", "/cancel", "/staff", "/start support", "/start sup_old_diagnostics", "ordinary text"] {
        f.message(text).await;
    }
    for data in ["dl", "s:menu", "s:new", "s:mine", "s:faq", "a:reply:1", "a:close:1"] {
        let cb: TgUpdate = serde_json::from_value(json!({ "update_id": 2, "callback_query": { "id": "cb", "data": data, "from": { "id": 77 }, "message": { "message_id": 1, "chat": { "id": 77, "type": "private" } } } })).unwrap();
        f.bot.handle_update(&cb).await;
    }
    let calls = f.sent.lock().unwrap();
    let mut urls = 0;
    for (method, payload) in calls.iter() {
        assert!(!["createForumTopic", "copyMessage", "sendChatAction"].contains(&method.as_str()));
        if let Some(rows) = payload["reply_markup"]["inline_keyboard"].as_array() {
            for row in rows {
                for button in row.as_array().unwrap() {
                    if button["url"] == eh_shared::links::SUPPORT_URL {
                        urls += 1;
                        assert!(button.get("callback_data").is_none());
                    }
                    if let Some(data) = button["callback_data"].as_str() {
                        assert!(!data.starts_with("s:") && !data.starts_with("a:"));
                    }
                }
            }
        }
    }
    assert!(urls >= 8);
    let rendered = serde_json::to_string(&*calls).unwrap();
    assert!(rendered.contains("Скачать установщик") && rendered.contains("Открыть страницу загрузки"));
    assert!(rendered.contains("https://github.com/owner/app/releases/latest"));
    assert_eq!(std::fs::read(f._dir.path().join("support.db")).unwrap(), b"historical support archive - do not open or migrate");
}

#[tokio::test]
async fn compatibility_api_does_not_store_diagnostics_or_require_login_for_contact() {
    let f = Fixture::new().await;
    let app = eh_server::app::build_router(f.state.clone());
    let response = app.clone().oneshot(Request::builder().uri("/api/v1/support/link").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let v: Value = serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(v["link"], eh_shared::links::SUPPORT_URL);
    let response = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/support/diagnostics")
                .header("content-type", "application/json")
                .body(Body::from(r#"{"lastError":"do not store"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::GONE);
    assert_eq!(std::fs::read(f._dir.path().join("support.db")).unwrap(), b"historical support archive - do not open or migrate");
}

#[tokio::test]
async fn group_messages_are_ignored_instead_of_forwarded_to_support() {
    let f = Fixture::new().await;
    let update: TgUpdate = serde_json::from_value(
        json!({ "update_id": 1, "message": { "message_id": 1, "chat": { "id": -100, "type": "supergroup" }, "from": { "id": 77 }, "text": "reply" } }),
    )
    .unwrap();
    f.bot.handle_update(&update).await;
    assert!(f.sent.lock().unwrap().is_empty());
}

#[tokio::test]
async fn banned_telegram_user_cannot_reenter_through_start_subscription_or_old_callbacks() {
    use eh_server::auth::{access::UserStatus,models::UserRole};
    let f=Fixture::new().await;
    let actor=f.state.identity.create_user(Some(999),"fixture-owner",UserRole::Owner).unwrap();
    let id=f.state.identity.create_user(Some(77),"fixture-banned",UserRole::User).unwrap();
    f.state.identity.set_access(actor,id,UserStatus::Banned,"fixture restriction",None).unwrap();
    for text in ["/start","/support","/devices","/start 0123456789abcdef0123456789abcdef"] { f.message(text).await; }
    for data in ["dl","installer","menu","login:sub:0123456789abcdef0123456789abcdef","s:new"] {
        let update:TgUpdate=serde_json::from_value(json!({"update_id":3,"callback_query":{"id":"restricted-cb","data":data,"from":{"id":77},"message":{"message_id":1,"chat":{"id":77,"type":"private"}}}})).unwrap();
        f.bot.handle_update(&update).await;
    }
    {
    let calls=f.sent.lock().unwrap();
    assert!(!calls.iter().any(|(method,_)|["sendDocument","getChatMember","copyMessage"].contains(&method.as_str())));
    for (_,body) in calls.iter().filter(|(method,_)|method=="sendMessage" || method=="editMessageText") {
        assert!(body["text"].as_str().unwrap().contains("доступ к Editor Helper ограничен"));
        let buttons=&body["reply_markup"]["inline_keyboard"];
        assert_eq!(buttons.as_array().unwrap().len(),1);
        assert_eq!(buttons[0][0]["url"],eh_shared::links::SUPPORT_URL);
    }
    }
    f.state.identity.set_access(actor,id,UserStatus::Active,"reviewed",None).unwrap();
    f.choose_russian().await;
    f.sent.lock().unwrap().clear();f.message("/start").await;
    assert!(f.sent.lock().unwrap().iter().any(|(_,v)|v["reply_markup"].to_string().contains("dl")));
}
