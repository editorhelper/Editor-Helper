//! Защита внешних ссылок от SSRF: сервер не ходит на localhost, во внутренние сети и на
//! служебные адреса — ни напрямую, ни через перенаправления, ни через DNS.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::Url;

fn host_is_localhost(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost") || host.to_lowercase().ends_with(".localhost")
}

fn parse(url: &str) -> Result<Url, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("Пустая ссылка.".into());
    }
    Url::parse(url).map_err(|_| "Ссылка не разбирается как абсолютный URL.".to_string())
}

/// Быстрая проверка без сети — для валидации ввода в админке.
pub fn validate_url(url: Option<&str>) -> Option<String> {
    let uri = match parse(url.unwrap_or("")) {
        Ok(u) => u,
        Err(e) => return Some(e),
    };
    if uri.scheme() != "http" && uri.scheme() != "https" {
        return Some(format!("Схема {} не поддерживается — только http и https.", uri.scheme()));
    }
    if !uri.username().is_empty() || uri.password().is_some() {
        return Some("Ссылки с логином/паролем в адресе (user@host) запрещены.".into());
    }
    let host = uri.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string();
    if host_is_localhost(&host) {
        return Some("Адрес localhost относится к запрещённым диапазонам.".into());
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked(ip) {
            return Some(format!("Адрес {host} относится к запрещённым диапазонам."));
        }
    }
    None
}

/// Только синтаксис (тестовый режим, где «внешний» источник поднят на localhost).
pub fn validate_url_syntax_only(url: Option<&str>) -> Option<String> {
    let uri = match parse(url.unwrap_or("")) {
        Ok(u) => u,
        Err(e) => return Some(e),
    };
    if uri.scheme() != "http" && uri.scheme() != "https" {
        return Some(format!("Схема {} не поддерживается — только http и https.", uri.scheme()));
    }
    if !uri.username().is_empty() || uri.password().is_some() {
        return Some("Ссылки с логином/паролем в адресе (user@host) запрещены.".into());
    }
    None
}

/// Полная проверка с разрешением DNS: домен может указывать на внутренний адрес.
pub async fn validate_resolved(url: &str) -> Option<String> {
    if let Some(e) = validate_url(Some(url)) {
        return Some(e);
    }
    let uri = Url::parse(url.trim()).ok()?;
    let host = uri.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string();
    if host.parse::<IpAddr>().is_ok() {
        return None;
    }
    let port = uri.port_or_known_default().unwrap_or(443);
    match tokio::net::lookup_host(format!("{host}:{port}")).await {
        Ok(addrs) => {
            let addrs: Vec<_> = addrs.collect();
            if addrs.is_empty() {
                return Some(format!("Домен {host} не разрешается ни в один адрес."));
            }
            for a in addrs {
                if is_blocked(a.ip()) {
                    return Some(format!("Домен {host} разрешается в запрещённый адрес {}.", a.ip()));
                }
            }
            None
        }
        Err(_) => Some(format!("Домен {host} не разрешается.")),
    }
}

pub fn is_blocked(ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    };
    if ip.is_loopback() || ip.is_unspecified() {
        return true;
    }
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => blocked_v6(v6),
    }
}

fn blocked_v4(ip: Ipv4Addr) -> bool {
    let b = ip.octets();
    match b[0] {
        10 | 127 | 0 => true,
        169 if b[1] == 254 => true,
        172 if (16..=31).contains(&b[1]) => true,
        192 if b[1] == 168 => true,
        100 if (b[1] & 0xC0) == 64 => true,
        x if x >= 224 => true,
        _ => false,
    }
}

fn blocked_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // link-local fe80::/10, site-local fec0::/10, уникальные локальные fc00::/7
    (s[0] & 0xffc0) == 0xfe80 || (s[0] & 0xffc0) == 0xfec0 || (s[0] & 0xfe00) == 0xfc00
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_internal_ranges() {
        for bad in [
            "http://127.0.0.1/x",
            "http://10.1.2.3/",
            "http://192.168.0.1",
            "http://172.20.0.1",
            "http://169.254.169.254/latest",
            "http://[::1]/",
            "http://[fd00::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost/",
            "http://a.localhost/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://224.0.0.1/",
        ] {
            assert!(validate_url(Some(bad)).is_some(), "{bad}");
        }
        assert!(validate_url(Some("ftp://example.com/a")).unwrap().contains("Схема ftp"));
        assert!(validate_url(Some("https://user:pw@example.com/")).unwrap().contains("логином"));
        assert_eq!(validate_url(Some("")).as_deref(), Some("Пустая ссылка."));
        assert_eq!(validate_url(Some("not a url")).as_deref(), Some("Ссылка не разбирается как абсолютный URL."));
        assert!(validate_url(Some("https://example.com/file.zip")).is_none());
        assert!(validate_url(Some("https://8.8.8.8/x")).is_none());
        assert!(validate_url_syntax_only(Some("http://127.0.0.1:5000/x")).is_none());
    }

    #[tokio::test]
    async fn dns_rebinding_is_caught() {
        assert!(validate_resolved("http://localhost.:80/").await.is_some());
        assert!(validate_resolved("https://no-such-host.invalid/").await.unwrap().contains("не разрешается"));
    }
}
