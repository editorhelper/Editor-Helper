use super::{
    access::{UserStatus, RESTRICTED},
    models::AuthSession,
};
use crate::app::{bearer_token, internal, json_response, message, ok_json, ClientInfo, IpRule, Shared};
use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
    routing::{get, post, put},
    Extension, Router,
};
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

tokio::task_local! { pub(crate) static CACHED_SESSION: Option<AuthSession>; }

pub fn restricted(status: UserStatus) -> Response {
    json_response(StatusCode::LOCKED, json!({"code":"ACCOUNT_RESTRICTED","status":status,"message":RESTRICTED,"supportUrl":eh_shared::links::SUPPORT_URL}))
}
pub async fn gate(State(state): State<Shared>, request: Request, next: Next) -> Response {
    if request.uri().path() == "/api/v1/health" {
        return next.run(request).await;
    }
    let ip = request.extensions().get::<ClientInfo>().and_then(|c| c.ip);
    let token = bearer_token(request.headers());
    if token.is_none() && !state.identity.has_ip_rules() {
        return CACHED_SESSION.scope(None, next.run(request)).await;
    }
    let token_copy = token.clone();
    let verified = state
        .identity
        .run(move |s| {
            if let Some(ip) = ip {
                if s.ip_denied(ip)? {
                    return Ok((true, UserStatus::Active, None));
                }
            }
            if let Some(t) = token_copy {
                let session = s.authenticate(&t)?;
                if session.is_none() {
                    let access = s.access_for_token(&t)?;
                    if access.status != UserStatus::Active {
                        return Ok((false, access.status, None));
                    }
                }
                if let (Some(user), Some(ip)) = (&session, ip) {
                    s.record_ip(user.user.id, ip)?;
                }
                Ok((false, UserStatus::Active, session))
            } else {
                Ok((false, UserStatus::Active, None))
            }
        })
        .await;
    let (denied, status, session) = match verified {
        Ok(v) => v,
        Err(e) => return internal(e),
    };
    if denied {
        return json_response(StatusCode::FORBIDDEN, json!({"code":"IP_RESTRICTED","message":RESTRICTED,"supportUrl":eh_shared::links::SUPPORT_URL}));
    }
    if status != UserStatus::Active {
        return restricted(status);
    }
    let guard_session = session.is_some();
    let response = CACHED_SESSION.scope(session, next.run(request)).await;
    // Не буферизуем тело. Каждую секунду, включая ожидание upstream, заново
    // проверяем сессию и IP. Уже отправленные байты отозвать технически нельзя.
    let json = response.headers().get("content-type").and_then(|h| h.to_str().ok()).is_some_and(|v| v.starts_with("application/json"));
    if guard_session && response.status().is_success() && !json {
        let (parts, body) = response.into_parts();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let data = body.into_data_stream();
        let guarded = stream::try_unfold((data, tick, state.identity.clone(), token.unwrap(), ip), |(mut data, mut tick, identity, token, ip)| async move {
            loop {
                tokio::select! { biased;
                    _=tick.tick()=>{
                        let t=token.clone();
                        let allowed=identity.run(move|s|Ok(s.authenticate(&t)?.is_some() && !ip.map(|ip|s.ip_denied(ip)).transpose()?.unwrap_or(false))).await.unwrap_or(false);
                        if !allowed { return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied,"Access revoked")); }
                    }
                    item=data.next()=>return match item {
                        Some(Ok(bytes))=>Ok(Some((bytes,(data,tick,identity,token,ip)))),
                        Some(Err(e))=>Err(std::io::Error::other(e)),None=>Ok(None),
                    }
                }
            }
        });
        Response::from_parts(parts, Body::from_stream(guarded))
    } else {
        response
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusInput {
    status: UserStatus,
    reason: String,
    until: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IpInput {
    cidr: String,
    #[serde(default)]
    reason: String,
    expires_at: Option<String>,
    #[serde(default)]
    confirm_impact: bool,
}
pub fn routes(state: &Shared) -> Router<Shared> {
    Router::new()
        .route("/admin/api/users/{id}/status", put(set_status))
        .route("/admin/api/users/{id}/access", get(access))
        .route("/admin/api/users/{id}/sessions", get(sessions))
        .route("/admin/api/users/{id}/sessions/revoke", post(revoke_sessions))
        .route("/admin/api/access/ip-rules", get(ip_rules).post(add_ip))
        .route("/admin/api/access/ip-rules/preview", post(preview_ip))
        .route("/admin/api/access/ip-rules/{id}/revoke", post(revoke_ip))
        .route_layer(middleware::from_fn_with_state(state.clone(), super::endpoints::require_owner))
}
async fn set_status(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<i64>, body: axum::body::Bytes) -> Response {
    let input: StatusInput = match crate::app::require_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let Some(owner) = session else {
        return message(StatusCode::UNAUTHORIZED, "Требуется Owner");
    };
    outcome(state.identity.run(move |s| s.set_access(owner.user.id, id, input.status, &input.reason, input.until.as_deref())).await)
}
async fn access(State(state): State<Shared>, Path(id): Path<i64>) -> Response {
    match state.identity.run(move |s| Ok(json!({"access":s.access_state(id)?,"ipHistory":s.ip_history(id)?}))).await {
        Ok(v) => ok_json(&v),
        Err(e) => internal(e),
    }
}
async fn sessions(State(state): State<Shared>, Path(id): Path<i64>) -> Response {
    match state.identity.run(move |s| s.active_sessions(id)).await {
        Ok(v) => ok_json(&v),
        Err(e) => internal(e),
    }
}
async fn revoke_sessions(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<i64>) -> Response {
    let Some(owner) = session else {
        return message(StatusCode::UNAUTHORIZED, "Требуется Owner");
    };
    outcome(state.identity.run(move |s| s.revoke_all_sessions(owner.user.id, id)).await)
}
async fn ip_rules(State(state): State<Shared>) -> Response {
    match state.identity.run(|s| s.ip_rules()).await {
        Ok(v) => ok_json(&v),
        Err(e) => internal(e),
    }
}
async fn preview_ip(State(state): State<Shared>, Extension(info): Extension<ClientInfo>, body: axum::body::Bytes) -> Response {
    let input: IpInput = match crate::app::require_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    let rule = match IpRule::parse(&input.cidr) {
        Ok(v) => v,
        Err(_) => return message(StatusCode::UNPROCESSABLE_ENTITY, "Неверный IP/CIDR"),
    };
    let own = info.ip.is_some_and(|ip| rule.contains(ip));
    match state.identity.run(move |s| s.ip_impact(&input.cidr)).await {
        Ok(users) => ok_json(
            &json!({"matchesCurrentAdmin":own,"affectedRecentConnections":users,"historyDays":30,"warning":"Общий IP может затрагивать других пользователей; бан аккаунта сам по себе IP не блокирует."}),
        ),
        Err(e) => internal(e),
    }
}
async fn add_ip(
    State(state): State<Shared>,
    Extension(session): Extension<Option<AuthSession>>,
    Extension(info): Extension<ClientInfo>,
    body: axum::body::Bytes,
) -> Response {
    let input: IpInput = match crate::app::require_body(&body) {
        Ok(v) => v,
        Err(r) => return r,
    };
    if !input.confirm_impact {
        return message(StatusCode::CONFLICT, "Сначала проверьте последствия и подтвердите IP-ограничение.");
    }
    let rule = match IpRule::parse(&input.cidr) {
        Ok(v) => v,
        Err(_) => return message(StatusCode::UNPROCESSABLE_ENTITY, "Неверный IP/CIDR"),
    };
    if info.ip.is_some_and(|ip| rule.contains(ip)) {
        return message(StatusCode::CONFLICT, "Нельзя заблокировать текущий адрес администратора.");
    }
    let Some(owner) = session else {
        return message(StatusCode::UNAUTHORIZED, "Требуется Owner");
    };
    outcome(state.identity.run(move |s| s.add_ip_rule(owner.user.id, &input.cidr, &input.reason, input.expires_at.as_deref())).await)
}
async fn revoke_ip(State(state): State<Shared>, Extension(session): Extension<Option<AuthSession>>, Path(id): Path<i64>) -> Response {
    let Some(owner) = session else {
        return message(StatusCode::UNAUTHORIZED, "Требуется Owner");
    };
    outcome(state.identity.run(move |s| s.revoke_ip_rule(owner.user.id, id)).await)
}
fn outcome(result: anyhow::Result<super::models::Outcome>) -> Response {
    match result {
        Ok((true, text)) => ok_json(&json!({"message":text})),
        Ok((false, text)) => message(StatusCode::UNPROCESSABLE_ENTITY, text),
        Err(e) => internal(e),
    }
}
