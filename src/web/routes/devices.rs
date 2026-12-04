//! Push-устройства: регистрация и удаление FCM-токена вызывающего.
use crate::{
    service,
    web::{
        AppState,
        auth::Caller,
        error::ApiError,
        extract::{ApiJson, ApiPath, BAD_REQUEST},
    },
};
use axum::{extract::State, http::StatusCode};

/// Тело `POST /api/devices`: FCM registration token устройства.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct DeviceBody {
    token: String,
}

/// Регистрирует устройство вызывающего (любая роль); повторная регистрация
/// тем же токеном обновляет владельца, а не создаёт вторую строку.
pub async fn register(
    State(state): State<AppState>,
    caller: Caller,
    ApiJson(body): ApiJson<DeviceBody>,
) -> Result<StatusCode, ApiError> {
    if body.token.is_empty() {
        return Err(ApiError::BadRequest(BAD_REQUEST.to_string()));
    }
    state
        .db
        .upsert_device(&body.token, caller.user.id, service::now_utc(&state.config))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Удаляет устройство вызывающего; чужой или уже удалённый токен — тоже 204.
pub async fn unregister(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(token): ApiPath<String>,
) -> Result<StatusCode, ApiError> {
    state.db.delete_device(&token, caller.user.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::{
        auth::{self, NO_AUTH, STRANGER},
        extract::BAD_REQUEST,
        testing::{self, TUTOR_ID},
    };
    use axum::{body::Body, http::{Method, Request, StatusCode}};
    use serde_json::{Value, json};
    use tower::ServiceExt;

    // Реалистичный FCM-токен: 160+ символов, содержит ':' и '-'.
    const FCM_TOKEN: &str = "dGVzdC1kZXZpY2UtdG9rZW4:APA91bF8k2xQ9mZpL4vR7nW3jY6hT0sD5cB1aE8fG2-xQ9mZpL4vR7nW3jY6hT0sD5cB1aE8fG2iK4oM6qS9uV3wX5yZ7bC0dE2fG4hJ6kL8mN0pQ2rS4tU6vW8xY0zA1bC3dE5fG7hJ9kL2mN4pQ";
    const FCM_TOKEN_2: &str = "c2Vjb25kLWRldmljZQ:APA91bSecondTokenWithDash-andMoreChars-0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    // Отдельные токены остальных ролей: регистрация не должна переносить чужие строки.
    const TUTOR_TOKEN: &str = "dHV0b3ItZGV2aWNl:APA91bTutorDeviceToken-withDash-0123456789abcdef0123456789abcdef0123456789abcdef";
    const PARENT_TOKEN: &str = "cGFyZW50LWRldmljZQ:APA91bParentDeviceToken-withDash-0123456789abcdef0123456789abcdef0123456789abcdef";
    const WEB_TOKEN: &str = "d2ViLWRldmljZQ:APA91bWebDeviceToken-withDash-0123456789abcdef0123456789abcdef0123456789abcdef";

    /// Запрос с `Authorization: Bearer …` и JSON-телом (образец — call_bearer в auth.rs).
    async fn call_bearer_json(
        router: &axum::Router,
        method: Method,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let bytes = match body {
            Some(v) => {
                request = request.header("content-type", "application/json");
                v.to_string().into_bytes()
            }
            None => Vec::new(),
        };
        let response = router.clone().oneshot(request.body(Body::from(bytes)).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let value = if bytes.is_empty() { Value::Null } else { serde_json::from_slice(&bytes).unwrap() };
        (status, value)
    }

    #[tokio::test]
    async fn register_upsert_any_role() {
        let app = testing::app("devices-register").await;
        let db = &app.state.db;
        testing::student(db, 42, "Маша").await;
        let post = |id: i64, token: &str| {
            testing::call(
                &app.router,
                Method::POST,
                "/api/devices",
                Some(id),
                Some(json!({ "token": token })),
            )
        };

        assert_eq!(post(42, FCM_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(db.devices_of_user(42).await.unwrap(), [FCM_TOKEN]);
        // Повторная регистрация тем же токеном обновляет строку, а не создаёт вторую.
        assert_eq!(post(42, FCM_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(db.devices_of_user(42).await.unwrap(), [FCM_TOKEN]);
        assert_eq!(post(42, FCM_TOKEN_2).await, (StatusCode::NO_CONTENT, Value::Null));
        let mut expected = vec![FCM_TOKEN.to_string(), FCM_TOKEN_2.to_string()];
        expected.sort();
        assert_eq!(db.devices_of_user(42).await.unwrap(), expected);

        // Репетитор: строка users обязательна (внешний ключ включён).
        db.upsert_user(&crate::models::User {
            id: TUTOR_ID,
            username: None,
            name: "Анна Петрова".into(),
        })
        .await
        .unwrap();
        assert_eq!(post(TUTOR_ID, TUTOR_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(db.devices_of_user(TUTOR_ID).await.unwrap(), [TUTOR_TOKEN]);

        testing::parent(db, 55, "Ольга").await;
        assert_eq!(post(55, PARENT_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(db.devices_of_user(55).await.unwrap(), [PARENT_TOKEN]);

        // Web-ученик с отрицательным id — как раз Android-вход по паролю.
        db.create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(post(-1, WEB_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(db.devices_of_user(-1).await.unwrap(), [WEB_TOKEN]);
    }

    #[tokio::test]
    async fn token_moves_between_users() {
        let app = testing::app("devices-move").await;
        let db = &app.state.db;
        testing::student(db, 42, "Маша").await;
        testing::student(db, 43, "Даша").await;
        let post = |id: i64| {
            testing::call(
                &app.router,
                Method::POST,
                "/api/devices",
                Some(id),
                Some(json!({ "token": FCM_TOKEN })),
            )
        };

        assert_eq!(post(42).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(post(43).await, (StatusCode::NO_CONTENT, Value::Null));
        // Одна строка на токен: владелец — последний зарегистрировавший.
        assert!(db.devices_of_user(42).await.unwrap().is_empty());
        assert_eq!(db.devices_of_user(43).await.unwrap(), [FCM_TOKEN]);
    }

    #[tokio::test]
    async fn delete_owner_scoped_idempotent() {
        let app = testing::app("devices-delete").await;
        let db = &app.state.db;
        testing::student(db, 42, "Маша").await;
        testing::student(db, 43, "Даша").await;
        let post = |id: i64, token: &str| {
            testing::call(
                &app.router,
                Method::POST,
                "/api/devices",
                Some(id),
                Some(json!({ "token": token })),
            )
        };
        assert_eq!(post(42, FCM_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(post(43, FCM_TOKEN_2).await, (StatusCode::NO_CONTENT, Value::Null));

        // Чужой токен не удаляется.
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{FCM_TOKEN}"),
                Some(43),
                None,
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(db.devices_of_user(42).await.unwrap(), [FCM_TOKEN]);

        // Владелец удаляет; повтор и неизвестный токен — тоже 204.
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{FCM_TOKEN}"),
                Some(42),
                None,
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(db.devices_of_user(42).await.unwrap().is_empty());
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{FCM_TOKEN}"),
                Some(42),
                None,
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                "/api/devices/unknown-token",
                Some(42),
                None,
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );

        // ':' в пути можно процент-кодировать: axum декодирует захват обратно.
        assert_eq!(post(42, FCM_TOKEN).await, (StatusCode::NO_CONTENT, Value::Null));
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{}", FCM_TOKEN.replace(':', "%3A")),
                Some(42),
                None,
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(db.devices_of_user(42).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn auth_required() {
        let app = testing::app("devices-auth").await;
        let db = &app.state.db;
        testing::student(db, 42, "Маша").await;
        let body = Some(json!({ "token": FCM_TOKEN }));

        assert_eq!(
            testing::call(&app.router, Method::POST, "/api/devices", None, body.clone()).await,
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_AUTH }))
        );
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{FCM_TOKEN}"),
                None,
                None,
            )
            .await,
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_AUTH }))
        );
        // Посторонний: строк пользователя 777 нет.
        assert_eq!(
            testing::call(&app.router, Method::POST, "/api/devices", Some(777), body.clone()).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
        assert_eq!(
            testing::call(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{FCM_TOKEN}"),
                Some(777),
                None,
            )
            .await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        // Bearer-сессия работает и на регистрацию, и на удаление.
        let token = auth::issue_session(db, 42, service::now_utc(&app.state.config))
            .await
            .unwrap();
        assert_eq!(
            call_bearer_json(&app.router, Method::POST, "/api/devices", Some(&token), body.clone()).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(db.devices_of_user(42).await.unwrap(), [FCM_TOKEN]);
        assert_eq!(
            call_bearer_json(
                &app.router,
                Method::DELETE,
                &format!("/api/devices/{FCM_TOKEN}"),
                Some(&token),
                None,
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(db.devices_of_user(42).await.unwrap().is_empty());

        // Cookie тоже работает.
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/devices",
            Some(&format!("session={token}")),
            Some("application/json"),
            json!({ "token": FCM_TOKEN }).to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Невалидный Bearer не откатывается к cookie: 401 NO_SESSION.
        assert_eq!(
            call_bearer_json(&app.router, Method::POST, "/api/devices", Some("unknown-token"), body).await,
            (StatusCode::UNAUTHORIZED, json!({ "error": auth::NO_SESSION }))
        );
    }

    #[tokio::test]
    async fn bad_body_is_400() {
        let app = testing::app("devices-badbody").await;
        let db = &app.state.db;
        testing::student(db, 42, "Маша").await;
        let bad = (StatusCode::BAD_REQUEST, json!({ "error": BAD_REQUEST }));

        // Нет поля и пустой токен.
        assert_eq!(
            testing::call(&app.router, Method::POST, "/api/devices", Some(42), Some(json!({}))).await,
            bad
        );
        assert_eq!(
            testing::call(
                &app.router,
                Method::POST,
                "/api/devices",
                Some(42),
                Some(json!({ "token": "" })),
            )
            .await,
            bad
        );
        // Битый JSON и верное тело без content-type.
        for (content_type, bytes) in [
            (Some("application/json"), b"{".to_vec()),
            (None, json!({ "token": FCM_TOKEN }).to_string().into_bytes()),
        ] {
            let (status, _, bytes) = testing::call_raw(
                &app.router,
                Method::POST,
                "/api/devices",
                Some(42),
                content_type,
                bytes,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": BAD_REQUEST })
            );
        }
        assert!(db.devices_of_user(42).await.unwrap().is_empty());
    }
}