//! Админ-API автоимпорта: состояние и счётчики для раздела «Автоимпорт», кнопка
//! «Проверить новые файлы», повторный разбор и полная проверка загрузки ресурса.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::app::{internal, json_response, message, require_body, Shared};
use crate::autoimport::model::{status, Item};

pub fn routes(state: &Shared) -> Router<Shared> {
    Router::new()
        .route("/admin/api/autoimport", get(overview))
        .route("/admin/api/autoimport/run", post(run_now))
        .route("/admin/api/autoimport/reanalyze", post(reanalyze))
        .route("/admin/api/autoimport/verify", post(verify))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct KeyInput {
    key: String,
}

fn item_view(i: &Item) -> Value {
    json!({
        "key": i.key,
        "postUrl": i.post_url,
        "status": i.status,
        "statusText": status::title(&i.status),
        "title": i.card_title.clone().or(i.product.clone()).unwrap_or_else(|| {
            i.files.first().map(|f| f.name.clone()).or_else(|| i.excluded.first().map(|e| e.name.clone())).unwrap_or_default()
        }),
        "product": i.product,
        "version": i.version,
        "kind": i.kind,
        "build": i.build,
        "method": i.method,
        "installer": i.installer,
        "detection": i.detection,
        "cardId": i.card_id,
        "cardTitle": i.card_title,
        "cardCreated": i.card_created,
        "packageId": i.package_id,
        "duplicateOf": i.duplicate_of,
        "size": i.size(),
        "files": i.files.iter().map(|f| json!({ "name": f.name, "sizeBytes": f.size_bytes, "sha256": f.sha256 })).collect::<Vec<_>>(),
        "excluded": i.excluded,
        "reason": i.reason,
        "review": i.review.iter().take(8).collect::<Vec<_>>(),
        "problems": i.problems.iter().take(8).collect::<Vec<_>>(),
        "error": i.error,
        "attempts": i.attempts,
        "nextRetryAt": i.next_retry_at,
        "archive": i.archive.as_ref().map(|a| json!({
            "format": a.format, "volumes": a.volumes, "files": a.files, "unpackedBytes": a.unpacked_bytes, "complete": a.complete,
            "encrypted": a.encrypted, "notable": a.notable.iter().take(12).collect::<Vec<_>>(), "requests": a.requests, "readBytes": a.read_bytes
        })),
        "verify": i.verify.as_ref().map(|v| json!({
            "at": v.at, "ok": v.ok, "bytes": v.bytes, "seconds": v.seconds, "crcChecked": v.crc_checked, "crcFailed": v.crc_failed,
            "crcUnverifiable": v.crc_unverifiable, "error": v.error, "notes": v.notes.iter().take(6).collect::<Vec<_>>(), "files": v.files,
            "retry": crate::autoimport::will_retry(i)
        })),
        "verifyRequested": i.verify_requested,
        "reanalyze": i.reanalyze,
        "firstSeenAt": i.first_seen_at,
        "updatedAt": i.updated_at,
        "history": i.history.iter().rev().take(8).collect::<Vec<_>>(),
    })
}

async fn overview(State(state): State<Shared>) -> Response {
    let s = match state.autoimport.load().await {
        Ok(s) => s,
        Err(e) => return internal(e),
    };
    let channel = crate::autoimport::resolve_channel(&state).await;
    let count = |f: &dyn Fn(&Item) -> bool| s.items.iter().filter(|i| f(i)).count();
    let counts = json!({
        "total": s.items.len(),
        "newFiles": count(&|i| matches!(i.status.as_str(), status::NEW | status::WAITING)),
        "waiting": count(&|i| i.status == status::WAITING),
        "imported": count(&|i| i.status == status::IMPORTED),
        "cardsCreated": count(&|i| i.card_created),
        "versions": count(&|i| i.status == status::IMPORTED && !i.card_created),
        "repacks": count(&|i| i.build.as_deref().is_some_and(|b| b.starts_with("RePack"))),
        "errors": count(&|i| matches!(i.status.as_str(), status::RETRY | status::FAILED)),
        "review": count(&|i| i.status == status::IMPORTED && !i.review.is_empty()),
        "blocked": count(&|i| i.status == status::BLOCKED),
        "duplicates": count(&|i| i.status == status::DUPLICATE),
        "linked": count(&|i| i.status == status::LINKED),
        "removed": count(&|i| i.status == status::REMOVED),
        "verified": count(&|i| i.verify.as_ref().is_some_and(|v| v.ok)),
        "verifyFailed": count(&|i| i.verify.as_ref().is_some_and(|v| !v.ok)),
    });
    let mut items: Vec<&Item> = s.items.iter().collect();
    items.sort_by_key(|i| std::cmp::Reverse(i.key.rsplit('/').next().and_then(|n| n.parse::<i64>().ok()).unwrap_or(0)));
    json_response(
        StatusCode::OK,
        json!({
            "enabled": state.config.autoimport && state.posts.is_configured(),
            "configured": state.posts.is_configured(),
            "channel": channel.as_ref().map(|(k, _)| k),
            "channelSource": channel.as_ref().map(|(_, s)| s),
            "intervalMinutes": state.config.autoimport_interval_minutes,
            "verifyMaxMb": state.config.autoimport_verify_max_mb,
            "running": state.autoimport.is_running(),
            "verifying": state.autoimport.is_verifying(),
            "current": state.autoimport.current(),
            "scannedTo": s.scanned_to,
            "messages": s.messages.len(),
            "lastRunAt": s.last_run_at,
            "lastSuccessAt": s.last_success_at,
            "lastError": s.last_error,
            "counts": counts,
            "items": items.into_iter().map(item_view).collect::<Vec<_>>(),
            "runs": s.runs.iter().rev().take(10).collect::<Vec<_>>(),
        }),
    )
}

/// Выключенный автоимпорт не запускает циклы — кнопки не должны обещать работу.
const DISABLED: &str = "Автоимпорт на сервере выключен (EDITORHELPER_AUTOIMPORT=false): канал не проверяется, файлы не скачиваются.";

async fn run_now(State(state): State<Shared>, _body: Bytes) -> Response {
    if !state.config.autoimport {
        return message(StatusCode::CONFLICT, DISABLED);
    }
    if !state.posts.is_configured() {
        return message(StatusCode::CONFLICT, "Чтение постов Telegram не настроено: автоимпорт не может проверить канал.");
    }
    if state.autoimport.is_running() {
        return json_response(StatusCode::ACCEPTED, json!({ "started": false, "message": "Проверка уже идёт." }));
    }
    state.autoimport.wake("manual");
    json_response(StatusCode::ACCEPTED, json!({ "started": true, "message": "Проверка новых файлов запущена." }))
}

async fn mark(state: &Shared, body: &Bytes, apply: impl FnOnce(&mut Item) + Send + 'static) -> Result<Value, Response> {
    if !state.config.autoimport {
        return Err(message(StatusCode::CONFLICT, DISABLED));
    }
    let input: KeyInput = require_body(body)?;
    let key = input.key.trim().to_string();
    if key.is_empty() {
        return Err(message(StatusCode::UNPROCESSABLE_ENTITY, "Укажите ресурс."));
    }
    let k = key.clone();
    let found = state
        .autoimport
        .update(move |s| match s.item_mut(&k) {
            Some(i) => {
                apply(i);
                Some(item_view(i))
            }
            None => None,
        })
        .await
        .map_err(internal)?;
    found.ok_or_else(|| message(StatusCode::NOT_FOUND, "Ресурс не найден."))
}

async fn reanalyze(State(state): State<Shared>, body: Bytes) -> Response {
    let at = chrono::Utc::now().timestamp();
    match mark(&state, &body, move |i| {
        i.reanalyze = true;
        i.attempts = 0;
        if matches!(i.status.as_str(), status::FAILED | status::RETRY) {
            i.status = status::NEW.into();
        }
        i.log(at, "Владелец запросил повторный разбор");
    })
    .await
    {
        Ok(v) => {
            state.autoimport.wake("reanalyze");
            json_response(StatusCode::ACCEPTED, json!({ "item": v, "message": "Ресурс будет разобран заново (поля, исправленные вручную, сохранятся)." }))
        }
        Err(r) => r,
    }
}

async fn verify(State(state): State<Shared>, body: Bytes) -> Response {
    let at = chrono::Utc::now().timestamp();
    match mark(&state, &body, move |i| {
        i.verify_requested = true;
        i.log(at, "Владелец запросил проверку загрузки");
    })
    .await
    {
        Ok(v) => {
            state.autoimport.wake_verify();
            json_response(StatusCode::ACCEPTED, json!({ "item": v, "message": "Файлы будут скачаны целиком и проверены." }))
        }
        Err(r) => r,
    }
}
