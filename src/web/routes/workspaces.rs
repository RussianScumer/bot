//! `POST /api/workspaces`: создание кабинета репетитора по подписи Telegram.
//!
//! Принимается только `initData` (не браузерная сессия и не Bearer). Credential
//! и закрытый флаг проверяются до разбора тела, а кабинет и его настройки не
//! читаются: повтор уже зарегистрированного не зависит от нечитаемого
//! `app_settings`. Флаг `registration_open` в проде ещё литерал `false`:
//! самостоятельная регистрация закрыта до аудита двух кабинетов (слайс 11),
//! открывают её только тесты через `web::testing::app_with_registration`.
use crate::{
    registration,
    service::Refusal,
    web::{AppState, auth::SignupUser, error::ApiError, extract::ApiJson},
};
use axum::{
    Json,
    extract::{FromRequest, Request, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

/// Регистрация закрыта флагом.
pub const REGISTRATION_CLOSED: &str = "Создание кабинета сейчас закрыто";
/// Кабинет создаёт только личность, доказанная подписью Telegram.
pub const TELEGRAM_ONLY: &str = "Создать кабинет можно только из Telegram";

#[derive(Deserialize)]
pub struct WorkspaceBody {
    pub name: String,
    pub timezone: String,
}

#[derive(Serialize)]
pub struct WorkspaceDto {
    pub workspace_id: i64,
    pub created: bool,
}

/// Создаёт кабинет и отвечает `201` впервые и `200` при повторе владельца.
pub async fn create(
    State(state): State<AppState>,
    signup: SignupUser,
    request: Request,
) -> Result<(StatusCode, Json<WorkspaceDto>), ApiError> {
    if !state.registration_open {
        return Err(ApiError::Forbidden(REGISTRATION_CLOSED));
    }
    if !signup.signed_init_data {
        return Err(ApiError::Unauthorized(TELEGRAM_ONLY));
    }
    // Тело читается только после credential и флага: без этого закрытый флаг с
    // битым телом отвечал бы 400, а не 403.
    let ApiJson(body) = ApiJson::<WorkspaceBody>::from_request(request, &state).await?;
    let seed = state.config.behavior().to_row();
    let user_name = signup.user.full_name();
    // Общая база: провижининг нового кабинета — глобальная запись личности.
    let workspace = registration::register_tutor(
        &state.db,
        signup.user.id,
        &user_name,
        &body.name,
        &body.timezone,
        &seed,
    )
    .await?;
    match workspace {
        Ok(workspace) => {
            let status = if workspace.created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            Ok((
                status,
                Json(WorkspaceDto {
                    workspace_id: workspace.tutor,
                    created: workspace.created,
                }),
            ))
        }
        Err(refusal) => match refusal.forbidden_text() {
            Some(text) => Err(ApiError::Forbidden(text)),
            None => Err(ApiError::Refused(Refusal::Invalid(refusal.text()))),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{REGISTRATION_CLOSED, TELEGRAM_ONLY};
    use crate::{
        config::BehaviorSettings,
        models::{AccountRole, PaymentSettings, TutorStatus, User},
        web::{
            auth::{BAD_AUTH, NO_AUTH, issue_session},
            extract::BAD_REQUEST,
            testing,
        },
    };
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use chrono::Utc;
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn post_workspace(
        app: &testing::TestApp,
        user: Option<i64>,
        body: Value,
    ) -> (StatusCode, Value) {
        testing::call(&app.router, Method::POST, "/api/workspaces", user, Some(body)).await
    }

    async fn post_workspace_cookie(
        app: &testing::TestApp,
        cookie: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/workspaces",
            Some(cookie),
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    }

    /// Запрос с явным credential и сырым телом: проверки порядка «credential →
    /// тело» и подписи, которую нельзя собрать через `testing::call`.
    async fn post_raw(
        app: &testing::TestApp,
        authorization: Option<&str>,
        cookie: Option<&str>,
        body: &[u8],
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/api/workspaces")
            .header("content-type", "application/json");
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        if let Some(value) = cookie {
            request = request.header("cookie", value);
        }
        let response = app
            .router
            .clone()
            .oneshot(request.body(Body::from(body.to_vec())).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (parts.status, value)
    }

    async fn count(app: &testing::TestApp, sql: &str) -> i64 {
        app.state.db.scalar_test_sql(sql).await.unwrap()
    }

    /// Тестовая обвязка держит пустые списки напоминаний, а строка настроек их
    /// не читает обратно; для регистрации нужен снимок, как у env, иначе
    /// повторный вызов не сможет прочитать настройки нового кабинета.
    fn use_stored_lists(app: &testing::TestApp) {
        app.state.config.set_behavior(BehaviorSettings {
            reminders: vec![5, 30, 1440],
            payment_reminders: vec![1, 3],
            homework_reminders: vec![3, 24],
            ..BehaviorSettings::test_default()
        });
    }

    #[tokio::test]
    async fn workspace_endpoint_201_then_200() {
        let app = testing::app_with_registration("workspace-create").await;
        use_stored_lists(&app);
        let (status, body) = post_workspace(
            &app,
            Some(777),
            json!({"name": "Кабинет Ивана", "timezone": "Europe/Moscow"}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body, json!({"workspace_id": 777, "created": true}));

        // Имя пользователя — из подписи Telegram, название кабинета — из тела.
        assert_eq!(
            app.state.db.user_by_id(777).await.unwrap().unwrap().name,
            "Анна Петрова"
        );
        let role = app.state.db.user_role(777).await.unwrap().unwrap();
        assert_eq!(role.role, Some(AccountRole::Tutor));
        assert_eq!(role.active_tutor_id, Some(777));
        let tutor = app.state.db.tutor_row(777).await.unwrap().unwrap();
        assert_eq!(tutor.name, "Кабинет Ивана");
        assert_eq!(tutor.status, TutorStatus::Active);
        assert!(tutor.activated_at.is_some());

        let mut expected = app.state.config.behavior().to_row();
        expected.timezone = "Europe/Moscow".to_string();
        assert_eq!(
            app.state.db.scoped(777).app_settings().await.unwrap().unwrap(),
            expected
        );
        assert_eq!(
            app.state.db.scoped(777).payment_settings().await.unwrap(),
            PaymentSettings::default()
        );
        assert_eq!(app.state.db.login_by_user_id(777).await.unwrap(), None);
        assert!(!app.state.db.can_register(777).await.unwrap());
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM app_settings WHERE owner_id = 777").await,
            1
        );
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM payment_settings WHERE owner_id = 777").await,
            1
        );

        // Повтор владельца: 200, ничего не переписано.
        let (status, body) = post_workspace(
            &app,
            Some(777),
            json!({"name": "Другой", "timezone": "Asia/Vladivostok"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"workspace_id": 777, "created": false}));
        let tutor = app.state.db.tutor_row(777).await.unwrap().unwrap();
        assert_eq!(tutor.name, "Кабинет Ивана");
        assert_eq!(
            app.state.db.scoped(777).app_settings().await.unwrap().unwrap(),
            expected
        );
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM app_settings WHERE owner_id = 777").await,
            1
        );
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM payment_settings WHERE owner_id = 777").await,
            1
        );
        assert_eq!(count(&app, "SELECT COUNT(*) FROM tutors WHERE id = 777").await, 1);
    }

    #[tokio::test]
    async fn workspace_endpoint_retry_ignores_unreadable_settings() {
        let app = testing::app_with_registration("workspace-retry-settings").await;
        use_stored_lists(&app);
        let body = json!({"name": "Кабинет Ивана", "timezone": "Europe/Moscow"});
        let (status, _) = post_workspace(&app, Some(777), body).await;
        assert_eq!(status, StatusCode::CREATED);

        // Настройки кабинета стали нечитаемыми для `Configs::get`: повтор не
        // должен их читать, иначе он падает 500 вместо идемпотентного 200.
        app.state
            .db
            .exec_test_sql("UPDATE app_settings SET reminder_minutes = '' WHERE owner_id = 777")
            .await
            .unwrap();

        let (status, body) = post_workspace(
            &app,
            Some(777),
            json!({"name": "Другой", "timezone": "Asia/Vladivostok"}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"workspace_id": 777, "created": false}));
        let tutor = app.state.db.tutor_row(777).await.unwrap().unwrap();
        assert_eq!(tutor.name, "Кабинет Ивана");
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM app_settings WHERE owner_id = 777").await,
            1
        );
    }

    #[tokio::test]
    async fn workspace_endpoint_flag_off_403() {
        let app = testing::app("workspace-flag-off").await;
        let (status, body) = post_workspace(
            &app,
            Some(777),
            json!({"name": "Кабинет", "timezone": "Europe/Moscow"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({"error": REGISTRATION_CLOSED}));
        assert!(app.state.db.tutor_row(777).await.unwrap().is_none());
        assert!(app.state.db.user_by_id(777).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_endpoint_flag_off_before_body() {
        let app = testing::app("workspace-flag-off-body").await;
        let tma = format!("tma {}", testing::init_data(777));
        let (status, body) = post_raw(&app, Some(&tma), None, b"{").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({"error": REGISTRATION_CLOSED}));
    }

    #[tokio::test]
    async fn workspace_endpoint_requires_initdata() {
        let app = testing::app_with_registration("workspace-initdata").await;
        app.state
            .db
            .upsert_user(&User {
                id: 500,
                username: None,
                name: "Без кабинета".into(),
            })
            .await
            .unwrap();
        let token = issue_session(&app.state.db, 500, Utc::now()).await.unwrap();
        let cookie = format!("session={token}");
        let body = json!({"name": "Кабинет", "timezone": "Europe/Moscow"});

        // Браузерная сессия без кабинета: регистрация на сайте вне области работ.
        let (status, body) = post_workspace_cookie(&app, &cookie, body.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"error": TELEGRAM_ONLY}));
        assert!(app.state.db.tutor_row(500).await.unwrap().is_none());

        // Без credential отвечает сам `credential`.
        let (status, body) = post_workspace(&app, None, body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"error": NO_AUTH}));
    }

    #[tokio::test]
    async fn workspace_endpoint_telegram_only_for_web_sessions() {
        let app = testing::app_with_registration("workspace-web-session").await;
        app.state
            .db
            .upsert_user(&User {
                id: 500,
                username: None,
                name: "Без кабинета".into(),
            })
            .await
            .unwrap();
        let token = issue_session(&app.state.db, 500, Utc::now()).await.unwrap();
        let body = json!({"name": "Кабинет", "timezone": "Europe/Moscow"}).to_string();

        // Bearer и cookie проходят проверку сессии, но не подпись Telegram.
        let (status, value) =
            post_raw(&app, Some(&format!("Bearer {token}")), None, body.as_bytes()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(value, json!({"error": TELEGRAM_ONLY}));
        let (status, value) =
            post_raw(&app, None, Some(&format!("session={token}")), body.as_bytes()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(value, json!({"error": TELEGRAM_ONLY}));
        assert!(app.state.db.tutor_row(500).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_endpoint_tampered_initdata_401() {
        let app = testing::app_with_registration("workspace-tampered").await;
        let data = testing::init_data(777);
        let tampered = data.replacen("auth_date=", "auth_date=9", 1);
        assert_ne!(tampered, data);
        let tma = format!("tma {tampered}");
        let body = json!({"name": "Кабинет", "timezone": "Europe/Moscow"}).to_string();

        let (status, value) = post_raw(&app, Some(&tma), None, body.as_bytes()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(value, json!({"error": BAD_AUTH}));
        assert!(app.state.db.user_by_id(777).await.unwrap().is_none());
        assert!(app.state.db.tutor_row(777).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_endpoint_checks_credential_before_body() {
        let app = testing::app_with_registration("workspace-body-order").await;

        // Без credential — 401, а не разбор тела.
        let (status, body) = post_raw(&app, None, None, b"{").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"error": NO_AUTH}));

        // Подпись проверяется до тела.
        let data = testing::init_data(777);
        let tma = format!("tma {}", data.replacen("auth_date=", "auth_date=9", 1));
        let (status, body) = post_raw(&app, Some(&tma), None, b"{").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(body, json!({"error": BAD_AUTH}));

        // С валидной подписью битое тело — обычный 400 разбора.
        let tma = format!("tma {}", testing::init_data(777));
        let (status, body) = post_raw(&app, Some(&tma), None, b"{").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body, json!({"error": BAD_REQUEST}));
        assert!(app.state.db.user_by_id(777).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_endpoint_invalid_name_422() {
        let app = testing::app_with_registration("workspace-invalid").await;
        let (status, body) = post_workspace(
            &app,
            Some(778),
            json!({"name": "   ", "timezone": "Europe/Moscow"}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body,
            json!({"error": "Название кабинета — от 1 до 80 символов"})
        );

        let (status, body) = post_workspace(
            &app,
            Some(778),
            json!({"name": "Кабинет", "timezone": "Марс"}),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body,
            json!({"error": "Часовой пояс должен быть названием часового пояса, \
                             например Europe/Moscow, а получено «Марс»"})
        );

        // Проверки идут до записи: ни пользователя, ни кабинета.
        assert!(app.state.db.tutor_row(778).await.unwrap().is_none());
        assert!(app.state.db.user_by_id(778).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_endpoint_existing_role_403() {
        let app = testing::app_with_registration("workspace-role").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let (status, body) = post_workspace(
            &app,
            Some(42),
            json!({"name": "Кабинет", "timezone": "Europe/Moscow"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(body, json!({"error": "У вас уже есть роль в сервисе"}));
        assert!(app.state.db.tutor_row(42).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn workspace_endpoint_suspended_403() {
        let app = testing::app_with_registration("workspace-suspended").await;
        use_stored_lists(&app);
        let body = json!({"name": "Кабинет", "timezone": "Europe/Moscow"});
        let (status, _) = post_workspace(&app, Some(777), body.clone()).await;
        assert_eq!(status, StatusCode::CREATED);
        app.state
            .db
            .exec_test_sql("UPDATE tutors SET status = 'suspended' WHERE id = 777")
            .await
            .unwrap();

        let (status, body) = post_workspace(&app, Some(777), body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            body,
            json!({"error": "Кабинет приостановлен. Напишите поддержке"})
        );
        assert_eq!(
            count(&app, "SELECT COUNT(*) FROM app_settings WHERE owner_id = 777").await,
            1
        );
    }
}