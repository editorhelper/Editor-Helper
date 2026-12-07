//! Почему сервер не отвечает: технические работы, нет интернета или сбой самого сервера.
//!
//! Работы показываются только когда о них сказал сервер (`/api/v1/status`) или его
//! статическая копия статуса (`/status/maintenance.json`, её отдаёт nginx и при
//! остановленном сервере). Неизвестная ошибка — «не удалось подключиться», не работы.

use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerHealth {
    /// Сервер отвечает, работ нет (или старый сервер, который о них не знает).
    Online,
    /// Технические работы; текст владельца, если он задан.
    Maintenance { message: Option<String> },
    /// Нет связи ни с сервером, ни с интернетом.
    NoInternet,
    /// Интернет есть, а сервер не отвечает или отвечает ошибкой.
    ServerDown,
}

/// Проверка связи — стандартные адреса Windows NCSI и Google; ничего о пользователе не передаётся.
pub const INTERNET_PROBES: &[&str] = &["http://www.msftconnecttest.com/connecttest.txt", "https://www.google.com/generate_204"];

const TIMEOUT: Duration = Duration::from_secs(6);

/// `{"maintenance": bool, "message": ...}` — и у API, и у статической копии.
fn parse(body: &str) -> Option<ServerHealth> {
    let v: serde_json::Value = serde_json::from_str(body.trim_start_matches('\u{feff}')).ok()?;
    let active = v.get("maintenance")?.as_bool()?;
    Some(if active {
        let message = v.get("message").and_then(|m| m.as_str()).map(str::trim).filter(|m| !m.is_empty()).map(str::to_string);
        ServerHealth::Maintenance { message }
    } else {
        ServerHealth::Online
    })
}

async fn get(http: &reqwest::Client, url: &str) -> Result<(u16, String), ()> {
    let response = http.get(url).timeout(TIMEOUT).send().await.map_err(|_| ())?;
    let status = response.status().as_u16();
    Ok((status, response.text().await.unwrap_or_default()))
}

pub async fn check(http: &reqwest::Client, base_url: &str, probes: &[&str]) -> ServerHealth {
    let base = base_url.trim().trim_end_matches('/');
    let api = get(http, &format!("{base}/api/v1/status")).await;
    match &api {
        Ok((200, body)) => {
            if let Some(h) = parse(body) {
                return h;
            }
        }
        // ответил, но не 5xx (например, старый сервер без /status — 404): сервер жив
        Ok((s, _)) if *s < 500 => return ServerHealth::Online,
        _ => {}
    }
    // сервер остановлен на время работ: статус отдаёт nginx
    if let Ok((200, body)) = get(http, &format!("{base}/status/maintenance.json")).await {
        if let Some(h @ ServerHealth::Maintenance { .. }) = parse(&body) {
            return h;
        }
    }
    if api.is_ok() {
        // до сервера дошли (nginx ответил 5xx) — интернет есть
        return ServerHealth::ServerDown;
    }
    for probe in probes {
        if get(http, probe).await.is_ok() {
            return ServerHealth::ServerDown;
        }
    }
    ServerHealth::NoInternet
}
