//! Браузерная сессия: вход через Telegram Login Widget и выход.
use crate::web::{AppState, auth, error::ApiError, extract::ApiJson};
use crate::{bot::role::Role, models::User, service};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};

/// Без проверки входа: выход доступен всегда, cookie стирается в любом случае.
pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    if let Some(token) = auth::cookie_session(&headers) {
        if let Err(err) = state.db.delete_session(&auth::session_hash(&token)).await {
            log::error!("Не удалось удалить сессию при выходе: {err:#}");
        }
    }
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::clear_session_cookie())],
    )
}

/// Вход через Telegram Login Widget: подпись → роль → сессия в cookie.
pub async fn telegram(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<auth::WidgetBody>,
) -> Result<impl IntoResponse, ApiError> {
    let user = auth::validate_widget(&body, state.bot.token(), chrono::Utc::now().timestamp())
        .map_err(ApiError::Unauthorized)?;
    if matches!(Role::of(&state.config, &state.db, user.id).await?, Role::Stranger) {
        return Err(ApiError::Forbidden(auth::STRANGER));
    }
    state
        .db
        .upsert_user(&User {
            id: user.id,
            username: body.username.clone(),
            name: user.full_name(),
        })
        .await?;
    let token = auth::issue_session(&state.db, user.id, service::now_utc(&state.config)).await?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::session_cookie(&token))],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{
        auth::{self, BAD_AUTH, EXPIRED, MAX_AGE_SECS, NO_SESSION, STRANGER},
        extract::BAD_REQUEST,
        testing::{self, TOKEN, TUTOR_ID},
    };
    use axum::http::Method;
    use serde_json::{Value, json};

    async fn tutor_session(app: &testing::TestApp) -> String {
        app.state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        auth::issue_session(
            &app.state.db,
            TUTOR_ID,
            crate::service::now_utc(&app.state.config),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn logout_deletes_session_and_clears_cookie() {
        let app = testing::app("auth-logout").await;
        let token = tutor_session(&app).await;
        let cookie = format!("session={token}");

        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/logout",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::clear_session_cookie()
        );

        // Та же cookie больше не работает.
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );

        // Повторный выход, выход без cookie и с неизвестной cookie — всегда 204.
        for cookie in [Some(cookie.as_str()), None, Some("session=unknown")] {
            let (status, headers, bytes) = testing::call_cookie(
                &app.router,
                Method::POST,
                "/api/auth/logout",
                cookie,
                None,
                Vec::new(),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert!(bytes.is_empty());
            assert_eq!(
                headers["set-cookie"].to_str().unwrap(),
                auth::clear_session_cookie()
            );
        }
    }

    #[tokio::test]
    async fn logout_keeps_other_sessions() {
        let app = testing::app("auth-logout-other").await;
        let a = tutor_session(&app).await;
        let b = auth::issue_session(
            &app.state.db,
            TUTOR_ID,
            crate::service::now_utc(&app.state.config),
        )
        .await
        .unwrap();

        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/logout",
            Some(&format!("session={a}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Умирает только названная сессия, остальные живут.
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={b}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// Тело виджета с подписью: `id`/`auth_date` — числа, остальные поля — строки.
    fn widget_body(fields: &[(&str, &str)], token: &str) -> Value {
        let hash = testing::sign_widget(fields, token);
        let mut body = serde_json::Map::new();
        for (k, v) in fields {
            let value = match *k {
                "id" | "auth_date" => json!(v.parse::<i64>().unwrap()),
                _ => json!(v),
            };
            body.insert((*k).to_string(), value);
        }
        body.insert("hash".to_string(), json!(hash));
        Value::Object(body)
    }

    /// Сырой токен сессии из заголовка Set-Cookie.
    fn session_token(headers: &axum::http::HeaderMap) -> String {
        let cookie = headers["set-cookie"].to_str().unwrap();
        cookie.strip_prefix("session=").unwrap().split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn widget_login_tutor() {
        let app = testing::app("auth-widget-tutor").await;
        let state = &app.state;
        let now = chrono::Utc::now().timestamp().to_string();
        let id = TUTOR_ID.to_string();
        let fields = [
            ("auth_date", now.as_str()),
            ("first_name", testing::FIRST_NAME),
            ("id", id.as_str()),
            ("last_name", testing::LAST_NAME),
            ("username", "anna_tutor"),
        ];
        let body = widget_body(&fields, TOKEN);
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&token)
        );

        // Выданная cookie работает на существующих маршрутах.
        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "tutor");
        assert_eq!(me["name"], "Анна Петрова");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/students",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let user = state.db.user_by_id(TUTOR_ID).await.unwrap().unwrap();
        assert_eq!(user.name, "Анна Петрова");
        assert_eq!(user.username.as_deref(), Some("anna_tutor"));
        assert_eq!(
            state
                .db
                .session_user(
                    &auth::session_hash(&token),
                    crate::service::now_utc(&state.config)
                )
                .await
                .unwrap(),
            Some(TUTOR_ID)
        );

        // Второй вход: только обязательные поля, необязательные — явные null (не подписаны).
        let mut minimal = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );
        minimal["last_name"] = json!(null);
        minimal["username"] = json!(null);
        minimal["photo_url"] = json!(null);
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            minimal.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert!(headers.get("set-cookie").is_some());
    }

    #[tokio::test]
    async fn widget_login_student() {
        let app = testing::app("auth-widget-student").await;
        let state = &app.state;
        testing::student(&state.db, 42, "Маша").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let fields = [
            ("auth_date", now.as_str()),
            ("first_name", "Мария"),
            ("id", "42"),
            ("last_name", "Иванова"),
            ("username", "masha"),
        ];
        let body = widget_body(&fields, TOKEN);
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);

        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "student");
        // Имя ученика в /api/me берётся из students.name — виджет его не трогает.
        assert_eq!(me["name"], "Маша");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/my",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Строка users обновлена: имя из виджета, username из виджета.
        let user = state.db.user_by_id(42).await.unwrap().unwrap();
        assert_eq!(user.name, "Мария Иванова");
        assert_eq!(user.username.as_deref(), Some("masha"));
        assert_eq!(
            state
                .db
                .session_user(
                    &auth::session_hash(&token),
                    crate::service::now_utc(&state.config)
                )
                .await
                .unwrap(),
            Some(42)
        );
    }

    #[tokio::test]
    async fn widget_stranger() {
        let app = testing::app("auth-widget-stranger").await;
        let state = &app.state;
        let now = chrono::Utc::now().timestamp().to_string();
        async fn post_stranger(
            router: &axum::Router,
            id: &str,
            now: &str,
        ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
            let body = widget_body(
                &[("auth_date", now), ("first_name", "Гость"), ("id", id)],
                TOKEN,
            );
            testing::call_cookie(
                router,
                Method::POST,
                "/api/auth/telegram",
                None,
                Some("application/json"),
                body.to_string().into_bytes(),
            )
            .await
        }

        // Посторонний: 403 без сессии и без строки users (роль проверяется до upsert).
        let (status, headers, bytes) = post_stranger(&app.router, "777", &now).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert!(state.db.user_by_id(777).await.unwrap().is_none());

        // Деактивированный ученик — тоже посторонний.
        testing::student(&state.db, 43, "Пётр").await;
        state.db.deactivate_student(43).await.unwrap();
        let (status, headers, bytes) = post_stranger(&app.router, "43", &now).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn widget_rejections() {
        let app = testing::app("auth-widget-bad").await;
        let now = chrono::Utc::now().timestamp();
        let now_str = now.to_string();
        let id = TUTOR_ID.to_string();
        let fields = [
            ("auth_date", now_str.as_str()),
            ("first_name", testing::FIRST_NAME),
            ("id", id.as_str()),
        ];
        let good = widget_body(&fields, TOKEN);
        let variant = |key: &str, value: Value| {
            let mut body = good.clone();
            body[key] = value;
            body
        };
        let missing = |key: &str| {
            let mut body = good.clone();
            body.as_object_mut().unwrap().remove(key);
            body
        };
        let bytes = |v: &Value| v.to_string().into_bytes();
        let bad_request = json!({ "error": BAD_REQUEST });
        let mut cases: Vec<(Option<&str>, Vec<u8>, StatusCode, Value)> = vec![
            (Some("application/json"), b"{".to_vec(), StatusCode::BAD_REQUEST, bad_request.clone()),
            (Some("application/json"), Vec::new(), StatusCode::BAD_REQUEST, bad_request.clone()),
            (Some("text/plain"), bytes(&good), StatusCode::BAD_REQUEST, bad_request.clone()),
            (None, bytes(&good), StatusCode::BAD_REQUEST, bad_request.clone()),
        ];
        for key in ["hash", "id", "first_name", "auth_date"] {
            cases.push((
                Some("application/json"),
                bytes(&missing(key)),
                StatusCode::BAD_REQUEST,
                bad_request.clone(),
            ));
        }
        // Числовые поля строками — не та форма тела.
        cases.push((
            Some("application/json"),
            bytes(&variant("id", json!("1"))),
            StatusCode::BAD_REQUEST,
            bad_request.clone(),
        ));
        cases.push((
            Some("application/json"),
            bytes(&variant("auth_date", json!(now_str))),
            StatusCode::BAD_REQUEST,
            bad_request,
        ));
        // Подпись не сошлась.
        let bad_auth = json!({ "error": BAD_AUTH });
        cases.push((
            Some("application/json"),
            bytes(&variant("first_name", json!("Другое"))),
            StatusCode::UNAUTHORIZED,
            bad_auth.clone(),
        ));
        cases.push((
            Some("application/json"),
            bytes(&widget_body(&fields, "0:other")),
            StatusCode::UNAUTHORIZED,
            bad_auth.clone(),
        ));
        cases.push((
            Some("application/json"),
            bytes(&variant("hash", json!("zz"))),
            StatusCode::UNAUTHORIZED,
            bad_auth,
        ));
        // Подпись верная, но auth_date устарел.
        let stale = (now - MAX_AGE_SECS - 10).to_string();
        let stale_body = widget_body(
            &[
                ("auth_date", stale.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );
        cases.push((
            Some("application/json"),
            bytes(&stale_body),
            StatusCode::UNAUTHORIZED,
            json!({ "error": EXPIRED }),
        ));

        for (content_type, body, expected_status, expected_json) in cases {
            let (status, headers, bytes) = testing::call_cookie(
                &app.router,
                Method::POST,
                "/api/auth/telegram",
                None,
                content_type,
                body,
            )
            .await;
            assert_eq!(status, expected_status, "{expected_json}");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                expected_json
            );
            assert!(headers.get("set-cookie").is_none());
        }
    }
}