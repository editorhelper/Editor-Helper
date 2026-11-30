//! Compatibility routes for older clients. No tickets, database access or diagnostics storage.
use crate::app::{json_response, Shared};
use axum::{
    http::StatusCode,
    response::Response,
    routing::{get, post},
    Router,
};
use serde_json::json;
async fn link() -> Response {
    json_response(StatusCode::OK, json!({ "link": eh_shared::links::SUPPORT_URL }))
}
async fn retired() -> Response {
    json_response(StatusCode::GONE, json!({ "message": "Тикеты отключены. Напишите напрямую @editorhelper_support.", "link": eh_shared::links::SUPPORT_URL }))
}
pub fn routes() -> Router<Shared> {
    Router::new().route("/api/v1/support/link", get(link)).route("/api/v1/support/diagnostics", post(retired))
}
