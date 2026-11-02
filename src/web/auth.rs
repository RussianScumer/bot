//! Вход в API: проверка подписи initData от Telegram и извлечение роли вызывающего.
use super::{AppState, error::ApiError};
use crate::{bot::role::Role, models::Student};
use axum::{extract::FromRequestParts, http::request::Parts};
use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Старше этого initData не принимается.
pub const MAX_AGE_SECS: i64 = 24 * 60 * 60;
pub const NO_AUTH: &str = "Откройте приложение из Telegram";
pub const BAD_AUTH: &str = "Подпись Telegram не сошлась. Откройте приложение заново";
pub const EXPIRED: &str = "Сессия устарела. Откройте приложение заново";
pub const STRANGER: &str = "Вы пока не записаны к репетитору";
#[cfg_attr(not(test), expect(dead_code, reason = "веб: задачи 08–11"))]
pub const TUTOR_ONLY: &str = "Это доступно только репетитору";
#[cfg_attr(not(test), expect(dead_code, reason = "веб: задачи 08–11"))]
pub const STUDENT_ONLY: &str = "Это доступно только ученикам";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct InitUser {
    pub id: i64,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
}

impl InitUser {
    /// Так же, как `User::full_name` в teloxide.
    pub fn full_name(&self) -> String {
        match &self.last_name {
            Some(last) => format!("{} {last}", self.first_name),
            None => self.first_name.clone(),
        }
    }
}

/// HMAC строки проверки ключом `HMAC_SHA256("WebAppData", token)`.
pub(crate) fn mac(token: &str, data_check_string: &str) -> HmacSha256 {
    let mut key =
        HmacSha256::new_from_slice(b"WebAppData").expect("HMAC принимает ключ любой длины");
    key.update(token.as_bytes());
    let secret = key.finalize().into_bytes();
    let mut mac = HmacSha256::new_from_slice(&secret).expect("HMAC принимает ключ любой длины");
    mac.update(data_check_string.as_bytes());
    mac
}

/// Проверяет initData по правилам Telegram и возвращает пользователя.
pub fn validate(init_data: &str, token: &str, now: i64) -> Result<InitUser, &'static str> {
    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(init_data.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let at = pairs
        .iter()
        .position(|(k, _)| k == "hash")
        .ok_or(BAD_AUTH)?;
    let (_, hash) = pairs.remove(at);
    if pairs.iter().any(|(k, _)| k == "hash") {
        return Err(BAD_AUTH);
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    if pairs.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(BAD_AUTH);
    }
    let data_check_string = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tag = hex::decode(hash).map_err(|_| BAD_AUTH)?;
    mac(token, &data_check_string)
        .verify_slice(&tag)
        .map_err(|_| BAD_AUTH)?;
    let field = |name: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let auth_date: i64 = field("auth_date")
        .and_then(|v| v.parse().ok())
        .ok_or(BAD_AUTH)?;
    if now - auth_date > MAX_AGE_SECS {
        return Err(EXPIRED);
    }
    field("user")
        .and_then(|v| serde_json::from_str(v).ok())
        .ok_or(BAD_AUTH)
}

fn authenticate(parts: &Parts, state: &AppState) -> Result<InitUser, ApiError> {
    let data = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("tma "))
        .ok_or(ApiError::Unauthorized(NO_AUTH))?;
    validate(data, state.bot.token(), chrono::Utc::now().timestamp())
        .map_err(ApiError::Unauthorized)
}

/// Любой допустимый вызывающий: репетитор или активный ученик.
pub struct Caller {
    pub user: InitUser,
    /// Никогда не `Role::Stranger`.
    pub role: Role,
}

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = authenticate(parts, state)?;
        let role = Role::of(&state.config, &state.db, user.id).await?;
        if matches!(role, Role::Stranger) {
            return Err(ApiError::Forbidden(STRANGER));
        }
        Ok(Caller { user, role })
    }
}

/// Только репетитор.
#[cfg_attr(not(test), expect(dead_code, reason = "веб: задачи 08–11"))]
pub struct Tutor {
    pub user: InitUser,
}

impl FromRequestParts<AppState> for Tutor {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = authenticate(parts, state)?;
        if !state.config.is_admin(user.id) {
            return Err(ApiError::Forbidden(TUTOR_ONLY));
        }
        Ok(Tutor { user })
    }
}

/// Только активный ученик.
#[cfg_attr(not(test), expect(dead_code, reason = "веб: задачи 08–11"))]
pub struct StudentCaller(pub Student);

impl FromRequestParts<AppState> for StudentCaller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let user = authenticate(parts, state)?;
        match Role::of(&state.config, &state.db, user.id).await? {
            Role::Student(student) => Ok(StudentCaller(student)),
            Role::Tutor => Err(ApiError::Forbidden(STUDENT_ONLY)),
            Role::Stranger => Err(ApiError::Forbidden(STRANGER)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing::{self, TOKEN, TUTOR_ID};
    use axum::{Json, Router, http::Method, routing::get};
    use serde_json::json;

    const VECTOR_TOKEN: &str = "5768337691:AAH5YkoiEuPk8-FZa32hStHTqXiLPtAEhx8";
    const VECTOR: &str = "query_id=AAHdF6IQAAAAAN0XohDhrOrc&user=%7B%22id%22%3A279058397%2C%22first_name%22%3A%22Vladislav%22%2C%22last_name%22%3A%22Kibenko%22%2C%22username%22%3A%22vdkfrost%22%2C%22language_code%22%3A%22ru%22%2C%22is_premium%22%3Atrue%7D&auth_date=1662771648&hash=c501b71e775f74ce10e377dea85a7ea24ecd640b223ea86dfe453e0eaed2e2b2";
    const VECTOR_DATE: i64 = 1662771648;

    #[test]
    fn known_vector() {
        let user = validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE + 60).unwrap();
        assert_eq!(user.id, 279058397);
        assert_eq!(user.full_name(), "Vladislav Kibenko");
    }

    #[test]
    fn known_vector_tampered() {
        let tampered = VECTOR.replace("auth_date=1662771648", "auth_date=1662771649");
        assert_eq!(
            validate(&tampered, VECTOR_TOKEN, VECTOR_DATE + 60),
            Err(BAD_AUTH)
        );
        assert_eq!(validate(VECTOR, "0:other", VECTOR_DATE + 60), Err(BAD_AUTH));
    }

    #[test]
    fn expiry() {
        assert!(validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE + MAX_AGE_SECS).is_ok());
        assert_eq!(
            validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE + MAX_AGE_SECS + 1),
            Err(EXPIRED)
        );
    }

    #[test]
    fn signature_field_is_signed() {
        let user = json!({"id": 5, "first_name": "Аня"}).to_string();
        let signed = testing::sign(
            &[("auth_date", "1000"), ("signature", "abc"), ("user", &user)],
            TOKEN,
        );
        assert!(validate(&signed, TOKEN, 1000).is_ok());
        let stripped = signed.replace("signature=abc&", "");
        assert_ne!(stripped, signed);
        assert_eq!(validate(&stripped, TOKEN, 1000), Err(BAD_AUTH));
    }

    #[test]
    fn malformed() {
        let user = json!({"id": 5, "first_name": "Аня"}).to_string();
        let good = testing::sign(&[("auth_date", "1000"), ("user", &user)], TOKEN);
        assert!(validate(&good, TOKEN, 1000).is_ok());
        let no_hash = good.split("&hash=").next().unwrap().to_string();
        let double = format!("{good}&hash=00");
        let no_user = testing::sign(&[("auth_date", "1000")], TOKEN);
        let no_date = testing::sign(&[("user", &user)], TOKEN);
        let bad_date = testing::sign(&[("auth_date", "x"), ("user", &user)], TOKEN);
        for data in [
            "",
            "hash=zz",
            no_hash.as_str(),
            double.as_str(),
            no_user.as_str(),
            no_date.as_str(),
            bad_date.as_str(),
        ] {
            assert_eq!(validate(data, TOKEN, 1000), Err(BAD_AUTH), "{data}");
        }
    }

    #[tokio::test]
    async fn extractors() {
        let test_app = testing::app("auth-extractors").await;
        let state = &test_app.state;
        state
            .db
            .upsert_user(&crate::models::User {
                id: 42,
                username: None,
                name: "Маша".into(),
            })
            .await
            .unwrap();
        state.db.add_student(42, "Маша", None).await.unwrap();
        let router = Router::new()
            .route(
                "/t",
                get(|t: Tutor| async move { Json(json!({"id": t.user.id})) }),
            )
            .route(
                "/s",
                get(|s: StudentCaller| async move { Json(json!({"id": s.0.user_id})) }),
            )
            .with_state(state.clone());
        let err = |text: &str| json!({ "error": text });

        let (status, body) = testing::call(&router, Method::GET, "/t", Some(TUTOR_ID), None).await;
        assert_eq!((status.as_u16(), body), (200, json!({"id": TUTOR_ID})));
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(TUTOR_ID), None).await;
        assert_eq!((status.as_u16(), body), (403, err(STUDENT_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(42), None).await;
        assert_eq!((status.as_u16(), body), (200, json!({"id": 42})));
        let (status, body) = testing::call(&router, Method::GET, "/t", Some(42), None).await;
        assert_eq!((status.as_u16(), body), (403, err(TUTOR_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(777), None).await;
        assert_eq!((status.as_u16(), body), (403, err(STRANGER)));
        let (status, body) = testing::call(&router, Method::GET, "/t", None, None).await;
        assert_eq!((status.as_u16(), body), (401, err(NO_AUTH)));
    }
}
