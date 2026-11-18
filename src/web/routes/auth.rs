//! `POST /api/auth/logout`: выход из браузерной сессии.
use crate::web::{AppState, auth};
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{
        auth::NO_SESSION,
        testing::{self, TUTOR_ID},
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
}