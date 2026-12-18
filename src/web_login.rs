//! Одноразовые ссылки для входа в браузере: бот отвечает на `/start weblogin`
//! ссылкой `{SITE_URL}/#/login/<токен>`, браузер меняет её на сессию один раз.
//! Токены создаёт `invite::new_token` — те же 20 символов, что у приглашений.

use crate::models::WebLogin;
use chrono::{DateTime, TimeDelta, Utc};
use url::Url;

/// Сколько минут действует ссылка входа.
pub const WEB_LOGIN_MINUTES: i64 = 10;

/// Почему ссылку входа нельзя обменять на сессию.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebLoginError {
    NotFound,
    Used,
    Expired,
}

/// До какого момента действует ссылка, созданная в `now`.
pub fn expires_at(now: DateTime<Utc>) -> DateTime<Utc> {
    now + TimeDelta::minutes(WEB_LOGIN_MINUTES)
}

/// Можно ли обменять ссылку в момент `now`. Как у приглашений: использованная —
/// «использована», даже если заодно и просрочена.
pub fn check(login: &WebLogin, now: DateTime<Utc>) -> Result<(), WebLoginError> {
    if login.used_at.is_some() {
        return Err(WebLoginError::Used);
    }
    if now >= login.expires_at {
        return Err(WebLoginError::Expired);
    }
    Ok(())
}

/// Ссылка для браузера: `SITE_URL` без завершающего слеша + `#/login/<токен>`.
pub fn link(site_url: &Url, token: &str) -> String {
    format!("{}/#/login/{token}", site_url.as_str().trim_end_matches('/'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn login(used_at: Option<DateTime<Utc>>) -> WebLogin {
        let created_at = Utc.with_ymd_and_hms(2026, 11, 18, 12, 0, 0).unwrap();
        WebLogin {
            token_hash: "abc".to_string(),
            user_id: 42,
            created_at,
            expires_at: expires_at(created_at),
            used_at,
        }
    }

    #[test]
    fn check_reports_each_reason() {
        let fresh = login(None);
        assert_eq!(check(&fresh, fresh.created_at), Ok(()));
        let last_second = fresh.expires_at - TimeDelta::seconds(1);
        assert_eq!(check(&fresh, last_second), Ok(()));
        assert_eq!(check(&fresh, fresh.expires_at), Err(WebLoginError::Expired));
        // Использованная — «использована», даже если заодно и просрочена.
        let used = login(Some(fresh.created_at));
        assert_eq!(check(&used, fresh.created_at), Err(WebLoginError::Used));
        assert_eq!(check(&used, fresh.expires_at), Err(WebLoginError::Used));
    }

    #[test]
    fn expires_is_ten_minutes() {
        assert_eq!(WEB_LOGIN_MINUTES, 10);
        let now = Utc.with_ymd_and_hms(2026, 11, 18, 12, 0, 0).unwrap();
        assert_eq!(expires_at(now) - now, TimeDelta::minutes(10));
    }

    #[test]
    fn link_format() {
        // Url нормализует голый хост до завершающего слеша — ссылка без него.
        let bare = Url::parse("https://site.example.ru").unwrap();
        let slash = Url::parse("https://site.example.ru/").unwrap();
        assert_eq!(link(&bare, "AbC123"), "https://site.example.ru/#/login/AbC123");
        assert_eq!(link(&slash, "AbC123"), "https://site.example.ru/#/login/AbC123");
    }
}