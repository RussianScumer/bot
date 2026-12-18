//! Ограничение частоты входа: окно 15 минут, счётчики в таблице `login_attempts`.

use axum::http::HeaderMap;
use std::net::{IpAddr, SocketAddr};

/// Сколько минут живут записи попыток входа.
pub const WINDOW_MINUTES: i64 = 15;
/// Сколько неудач по одному логину или `user:<id>` блокируют вход.
pub const MAX_LOGIN_FAILURES: i64 = 5;
/// Сколько попыток с одного IP блокируют вход.
pub const MAX_IP_ATTEMPTS: i64 = 20;

/// Доверенный ли адрес прокси; IPv4-mapped IPv6 сравнивается как IPv4.
pub fn is_trusted_proxy(ip: IpAddr, trusted: &[IpAddr]) -> bool {
    let ip = ip.to_canonical();
    trusted.iter().any(|candidate| candidate.to_canonical() == ip)
}

/// IP клиента: адрес соединения, а заголовки — только от доверенного прокси.
///
/// `CF-Connecting-IP` приложение никогда не читает. Без соединения (тесты
/// роутера без ConnectInfo) — `"unknown"`. С доверенного прокси берётся самый
/// правый валидный недоверенный хоп `X-Forwarded-For`; битый хоп закрывает выбор
/// на адресе соединения, чтобы нельзя было подставить более ранний хоп.
pub fn client_ip(headers: &HeaderMap, peer: Option<SocketAddr>, trusted: &[IpAddr]) -> String {
    let Some(peer) = peer else {
        return "unknown".to_string();
    };
    let peer_ip = peer.ip().to_canonical();
    if !is_trusted_proxy(peer_ip, trusted) {
        return peer_ip.to_string();
    }
    let mut hops: Vec<&str> = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        let Ok(value) = value.to_str() else {
            return peer_ip.to_string();
        };
        hops.extend(value.split(',').map(str::trim).filter(|hop| !hop.is_empty()));
    }
    for hop in hops.iter().rev() {
        let Ok(ip) = hop.parse::<IpAddr>() else {
            return peer_ip.to_string();
        };
        let ip = ip.to_canonical();
        if !is_trusted_proxy(ip, trusted) {
            return ip.to_string();
        }
    }
    peer_ip.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::str::FromStr;

    fn peer(ip: Ipv4Addr) -> SocketAddr {
        SocketAddr::from((ip, 5000))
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

    fn ips(values: &[&str]) -> Vec<IpAddr> {
        values.iter().map(|value| value.parse().unwrap()).collect()
    }

    #[test]
    fn untrusted_peer_ignores_forwarding_headers() {
        let trusted = crate::config::default_trusted_proxies();
        let remote = peer(Ipv4Addr::new(198, 51, 100, 9));
        let headers = headers(&[
            ("cf-connecting-ip", "203.0.113.7"),
            ("x-forwarded-for", "203.0.113.8, 203.0.113.9"),
        ]);
        assert_eq!(client_ip(&headers, Some(remote), &trusted), "198.51.100.9");
    }

    #[test]
    fn trusted_peer_ignores_cf_connecting_ip() {
        let trusted = crate::config::default_trusted_proxies();
        let local = SocketAddr::from(([127, 0, 0, 1], 5000));
        let headers = headers(&[("cf-connecting-ip", "203.0.113.7")]);
        assert_eq!(client_ip(&headers, Some(local), &trusted), "127.0.0.1");
    }

    #[test]
    fn trusted_peer_picks_rightmost_untrusted_hop() {
        let trusted = ips(&["127.0.0.1", "10.0.0.1"]);
        let local = SocketAddr::from(([127, 0, 0, 1], 5000));
        let headers = headers(&[("x-forwarded-for", "203.0.113.5, 10.0.0.1")]);
        assert_eq!(client_ip(&headers, Some(local), &trusted), "203.0.113.5");
    }

    #[test]
    fn multiple_xff_headers_and_whitespace() {
        let trusted = ips(&["127.0.0.1", "10.0.0.1"]);
        let local = SocketAddr::from(([127, 0, 0, 1], 5000));
        let headers = headers(&[
            ("x-forwarded-for", "203.0.113.5, 10.0.0.1"),
            ("x-forwarded-for", " 203.0.113.6 , "),
        ]);
        assert_eq!(client_ip(&headers, Some(local), &trusted), "203.0.113.6");
    }

    #[test]
    fn no_peer_with_headers_is_unknown() {
        let trusted = crate::config::default_trusted_proxies();
        let headers = headers(&[
            ("cf-connecting-ip", "203.0.113.7"),
            ("x-forwarded-for", "203.0.113.8"),
        ]);
        assert_eq!(client_ip(&headers, None, &trusted), "unknown");
    }

    #[test]
    fn no_headers_uses_peer_ip() {
        let trusted = crate::config::default_trusted_proxies();
        let local = SocketAddr::from(([127, 0, 0, 1], 5000));
        assert_eq!(client_ip(&HeaderMap::new(), Some(local), &trusted), "127.0.0.1");
    }

    #[test]
    fn malformed_rightmost_hop_fails_closed_to_peer() {
        let trusted = ips(&["127.0.0.1", "10.0.0.1"]);
        let local = SocketAddr::from(([127, 0, 0, 1], 5000));
        let headers = headers(&[("x-forwarded-for", "203.0.113.5, not-an-ip")]);
        assert_eq!(client_ip(&headers, Some(local), &trusted), "127.0.0.1");
    }

    #[test]
    fn ipv4_mapped_ipv6_is_canonicalized() {
        let trusted = ips(&["127.0.0.1", "::ffff:10.0.0.1"]);
        let mapped_peer = SocketAddr::from((
            IpAddr::V6("::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap()),
            5000,
        ));
        let headers = headers(&[("x-forwarded-for", "::ffff:203.0.113.5, ::ffff:10.0.0.1")]);
        assert_eq!(client_ip(&headers, Some(mapped_peer), &trusted), "203.0.113.5");
        assert_eq!(
            client_ip(&HeaderMap::new(), Some(mapped_peer), &trusted),
            "127.0.0.1"
        );
        assert!(is_trusted_proxy(
            "::ffff:10.0.0.1".parse().unwrap(),
            &ips(&["10.0.0.1"])
        ));
        assert!(is_trusted_proxy(
            "10.0.0.1".parse().unwrap(),
            &ips(&["::ffff:10.0.0.1"])
        ));
    }

    #[test]
    fn default_trusted_proxies_are_loopback_only() {
        let trusted = crate::config::default_trusted_proxies();
        assert_eq!(trusted, ips(&["127.0.0.1", "::1"]));
        let local_v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, 5000));
        let headers = headers(&[("x-forwarded-for", "203.0.113.7")]);
        assert_eq!(client_ip(&headers, Some(local_v6), &trusted), "203.0.113.7");
    }
}
