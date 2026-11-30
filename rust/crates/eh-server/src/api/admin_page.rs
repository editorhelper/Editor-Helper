//! Страница админки с CSP на nonce: выполняется только свой скрипт, внедрённая
//! разметка из данных карточки не получит доступа к сессии владельца.

use axum::extract::State;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use base64::Engine;
use rand::RngCore;

use crate::app::Shared;

pub fn routes() -> Router<Shared> {
    Router::new().route("/admin", get(page)).route("/admin/index.html", get(page))
}

pub fn load(content_root: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(content_root.join("wwwroot").join("index.html")).ok()
}

async fn page(State(state): State<Shared>) -> Response {
    let Some(html) = state.admin_page.as_deref() else { return StatusCode::NOT_FOUND.into_response() };
    let mut bytes = [0u8; 18];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let nonce = base64::engine::general_purpose::STANDARD.encode(bytes);
    let body = html.replace("<script>", &format!("<script nonce=\"{nonce}\">"));
    let mut response = body.into_response();
    let h = response.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    if let Ok(csp) = HeaderValue::from_str(&format!(
        "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
    )) {
        h.insert("content-security-policy", csp);
    }
    response
}
