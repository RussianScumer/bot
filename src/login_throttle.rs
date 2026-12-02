//! Ограничение частоты входа: окно 15 минут, счётчики в таблице `login_attempts`.

use axum::http::HeaderMap;
use std::net::SocketAddr;

/// Сколько минут живут записи попыток входа.
pub const WINDOW_MINUTES: i64 = 15;
/// Сколько неудач по одному логину или `user:<id>` блокируют вход.
pub const MAX_LOGIN_FAILURES: i64 = 5;
/// Сколько попыток с одного IP блокируют вход.
pub const MAX_IP_ATTEMPTS: i64 = 20;

/// IP клиента: `CF-Connecting-IP` → последний (правый) непустой хоп `X-Forwarded-For`
/// → адрес соединения. Без всех источников — `"unknown"` (тесты роутера без ConnectInfo).
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>) -> String {
    for value in headers.get_all("cf-connecting-ip") {
        let Ok(value) = value.to_str() else { continue };
        let value = value.trim();
        if !value.is_empty() {
            return value.to_string();
        }
    }
    let last_hop = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|hop| !hop.is_empty())
        .last();
    if let Some(hop) = last_hop {
        return hop.to_string();
    }
    match peer {
        Some(addr) => addr.ip().to_string(),
        None => "unknown".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::net::Ipv4Addr;
    use std::str::FromStr;

    fn peer() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::new(10, 0, 0, 1), 5000))
    }

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.append(
                axum::http::HeaderName::from_str(name).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    #[test]
    fn client_ip_priority() {
        // CF-Connecting-IP важнее X-Forwarded-For и адреса соединения.
        assert_eq!(
            client_ip(
                &headers(&[
                    ("cf-connecting-ip", "203.0.113.7"),
                    ("x-forwarded-for", "1.1.1.1, 2.2.2.2"),
                ]),
                Some(peer())
            ),
            "203.0.113.7"
        );
        // Без CF — последний хоп X-Forwarded-For.
        assert_eq!(
            client_ip(&headers(&[("x-forwarded-for", "1.1.1.1, 2.2.2.2")]), Some(peer())),
            "2.2.2.2"
        );
        // Пустые и пробельные хопы пропускаются.
        assert_eq!(
            client_ip(&headers(&[("x-forwarded-for", " 1.1.1.1 , , 3.3.3.3 , ")]), None),
            "3.3.3.3"
        );
        // Пустой CF не перекрывает XFF.
        assert_eq!(
            client_ip(
                &headers(&[("cf-connecting-ip", "  "), ("x-forwarded-for", "4.4.4.4")]),
                None
            ),
            "4.4.4.4"
        );
        // Только адрес соединения.
        assert_eq!(client_ip(&HeaderMap::new(), Some(peer())), "10.0.0.1");
        // Нет ни заголовков, ни соединения.
        assert_eq!(client_ip(&HeaderMap::new(), None), "unknown");
    }
}