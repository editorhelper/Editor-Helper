//! Состояние сервиса для приложения: идут ли технические работы. Публично и без входа —
//! клиент спрашивает его, чтобы отличить работы от обрыва связи. Управление — только Owner.

use axum::body::Bytes;
use axum::extract::State;
use axum::Extension;
use axum::http::StatusCode;
use axum::middleware;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use serde::Deserialize;
use serde_json::json;

use crate::app::{json_response, message, require_body, Shared};
use crate::auth::models::AuthSession;
use crate::maintenance::MaintenanceState;

pub fn routes(state: &Shared) -> Router<Shared> {
    let admin = Router::new()
        .route("/admin/api/maintenance", get(admin_get).put(admin_set))
        .route_layer(middleware::from_fn_with_state(state.clone(), crate::auth::endpoints::require_owner));
    Router::new().route("/api/v1/status", get(status)).merge(admin)
}

pub fn status_json(s: &MaintenanceState) -> serde_json::Value {
    json!({ "maintenance": s.active, "message": s.active.then(|| s.text()), "since": s.since, "updatedAt": s.updated_at })
}

async fn status(State(state): State<Shared>) -> Response {
    let mut r = json_response(StatusCode::OK, status_json(&state.maintenance.get()));
    r.headers_mut().insert(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
    r
}

async fn admin_get(State(state): State<Shared>) -> Response {
    json_response(StatusCode::OK, status_json(&state.maintenance.get()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetInput {
    active: bool,
    #[serde(default)]
    message: Option<String>,
}

async fn admin_set(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, body: Bytes) -> Response {
    let input: SetInput = match require_body(&body) {
        Ok(i) => i,
        Err(r) => return r,
    };
    let actor = session.map(|s| s.user.id);
    match state.maintenance.set(input.active, input.message) {
        Ok(s) => {
            let action = if s.active { "maintenance.on" } else { "maintenance.off" };
            let _ = state.identity.run(move |st| st.add_audit(actor, action, None, Some("app"))).await;
            json_response(StatusCode::OK, status_json(&s))
        }
        Err(e) => {
            tracing::error!("Режим работ не сохранён: {e}");
            message(StatusCode::INTERNAL_SERVER_ERROR, "Не удалось сохранить режим работ.")
        }
    }
}
