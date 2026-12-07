//! `GET /api/me`: кто вызывает и настройки расписания.
use crate::{
    bot::role::Role,
    web::{
        AppState,
        auth::Caller,
        dto::{ViewerTz, local},
        error::ApiError,
        extract::ApiJson,
    },
};
use axum::{Json, extract::State};
use chrono::{NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Me {
    role: &'static str,
    name: String,
    /// Telegram id или синтетический отрицательный id web-аккаунта.
    id: i64,
    /// Логин входа по паролю; null — вход только через Telegram.
    login: Option<String>,
    tz: &'static str,
    /// Whether the viewer's own stored zone is in effect.
    tz_set: bool,
    work_start: String,
    work_end: String,
    step_minutes: u64,
    lesson_minutes: u64,
    today: NaiveDate,
}

pub async fn me(
    State(state): State<AppState>,
    caller: Caller,
) -> Result<Json<Me>, ApiError> {
    let behavior = state.config.behavior();
    let Caller { user, role } = caller;
    let (role, name, tz, tz_set) = match role {
        Role::Tutor => ("tutor", user.full_name(), behavior.timezone, false),
        Role::Student(student) => {
            let viewer = ViewerTz::load(&state.db, behavior.timezone, user.id).await?;
            ("student", student.name, viewer.tz, viewer.stored)
        }
        Role::Parent(parent) => {
            let viewer = ViewerTz::load(&state.db, behavior.timezone, user.id).await?;
            ("parent", parent.name, viewer.tz, viewer.stored)
        }
        Role::Stranger => unreachable!("Caller не пропускает посторонних"),
    };
    Ok(Json(Me {
        role,
        name,
        id: user.id,
        login: state.db.login_by_user_id(user.id).await?,
        tz: tz.name(),
        tz_set,
        work_start: behavior.day_start.format("%H:%M").to_string(),
        work_end: behavior.day_end.format("%H:%M").to_string(),
        step_minutes: behavior.step_minutes,
        lesson_minutes: behavior.lesson_minutes,
        today: today(&state, tz),
    }))
}

/// Today's date in `tz` at the same instant as the config clock.
fn today(state: &AppState, tz: Tz) -> NaiveDate {
    local(tz, state.config.now().with_timezone(&Utc)).date()
}

/// Body of `PUT /api/me/timezone`.
#[derive(Deserialize)]
pub struct TzBody {
    tz: String,
}

/// Response of `PUT /api/me/timezone`: effective zone and today in it.
#[derive(Serialize)]
pub struct TzDto {
    tz: &'static str,
    today: NaiveDate,
}

pub async fn set_timezone(
    State(state): State<AppState>,
    caller: Caller,
    ApiJson(body): ApiJson<TzBody>,
) -> Result<Json<TzDto>, ApiError> {
    let requested = crate::config::parse_zone("TIMEZONE", &body.tz)
        .map_err(|_| ApiError::BadRequest("Неверный часовой пояс".into()))?;
    let behavior = state.config.behavior();
    let Caller { user, role } = caller;
    let tz = match role {
        Role::Tutor => behavior.timezone,
        Role::Student(_) | Role::Parent(_) => state
            .db
            .init_user_timezone(user.id, requested)
            .await?
            .unwrap_or(behavior.timezone),
        Role::Stranger => unreachable!("Caller не пропускает посторонних"),
    };
    Ok(Json(TzDto {
        tz: tz.name(),
        today: today(&state, tz),
    }))
}

#[cfg(test)]
mod tests {
    use crate::web::{
        auth::{BAD_AUTH, NO_AUTH, STRANGER},
        extract::BAD_REQUEST,
        testing::{self, TUTOR_ID},
    };
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    async fn get_me(app: &testing::TestApp, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, "/api/me", user, None).await
    }

    async fn put_tz(app: &testing::TestApp, user: Option<i64>, body: Value)
        -> (StatusCode, Value)
    {
        testing::call(&app.router, Method::PUT, "/api/me/timezone", user, Some(body)).await
    }

    fn day(app: &testing::TestApp, tz: chrono_tz::Tz) -> String {
        app.state
            .config
            .now()
            .with_timezone(&tz)
            .date_naive()
            .to_string()
    }

    #[tokio::test]
    async fn me_by_role() {
        let app = testing::app("me").await;
        let router = &app.router;
        let get = |id| testing::call(router, Method::GET, "/api/me", id, None);

        assert_eq!(
            get(None).await,
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_AUTH }))
        );
        assert_eq!(
            get(Some(777)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        let today = app.state.config.now().date_naive().to_string();
        assert_eq!(
            get(Some(TUTOR_ID)).await,
            (
                StatusCode::OK,
                json!({
                    "role": "tutor", "name": "Анна Петрова", "id": TUTOR_ID, "login": null, "tz": "UTC",
                    "tz_set": false,
                    "work_start": "09:00", "work_end": "21:00",
                    "step_minutes": 60, "lesson_minutes": 60, "today": today,
                })
            )
        );

        app.state
            .db
            .upsert_user(&crate::models::User {
                id: 42,
                username: None,
                name: "Маша".into(),
            })
            .await
            .unwrap();
        app.state.db.add_student(42, "Маша", None).await.unwrap();
        let (status, body) = get(Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");
        assert_eq!(body["name"], "Маша");
        assert_eq!(body["id"], 42);
        assert_eq!(body["login"], Value::Null);
        assert_eq!(body["tz"], "UTC");
        assert_eq!(body["tz_set"], false);

        // Web-ученик: отрицательный id и логин по паролю; tma подписывает его тоже.
        app.state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, body) = get(Some(-1)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], -1);
        assert_eq!(body["login"], "79991234567");

        app.state.db.deactivate_student(42).await.unwrap();
        assert_eq!(
            get(Some(42)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        // Родитель: роль parent, имя из parents.name; неактивный — посторонний.
        testing::parent(&app.state.db, 55, "Ольга").await;
        let (status, body) = get(Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "parent");
        assert_eq!(body["name"], "Ольга");
        assert_eq!(body["tz_set"], false);
        app.state.db.deactivate_parent(55).await.unwrap();
        assert_eq!(
            get(Some(55)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
    }

    #[tokio::test]
    async fn me_uses_stored_zone_or_falls_back() {
        let app = testing::app("me-zone").await;
        testing::student(&app.state.db, 42, "Маша").await;

        app.state
            .db
            .set_user_timezone(42, "Asia/Vladivostok")
            .await
            .unwrap();
        let (status, body) = get_me(&app, Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_eq!(body["tz_set"], true);
        assert_eq!(body["today"], day(&app, chrono_tz::Asia::Vladivostok));

        // An unparseable stored value falls back to the global zone, not a 500.
        app.state.db.set_user_timezone(42, "Марс").await.unwrap();
        let (status, body) = get_me(&app, Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "UTC");
        assert_eq!(body["tz_set"], false);
        assert_eq!(body["today"], day(&app, chrono_tz::UTC));
    }

    #[tokio::test]
    async fn put_timezone_first_valid_wins() {
        let app = testing::app("me-tz-first").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let vladivostok = day(&app, chrono_tz::Asia::Vladivostok);

        let (status, body) = put_tz(&app, Some(42), json!({"tz": "Asia/Vladivostok"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"tz": "Asia/Vladivostok", "today": vladivostok})
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );

        // A second valid request returns the stored winner without overwriting it.
        let (status, body) = put_tz(&app, Some(42), json!({"tz": "Europe/Moscow"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"tz": "Asia/Vladivostok", "today": vladivostok})
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );

        let (status, body) = get_me(&app, Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "Asia/Vladivostok");
        assert_eq!(body["tz_set"], true);
        assert_eq!(body["today"], vladivostok);
    }

    #[tokio::test]
    async fn put_timezone_replaces_invalid_stored() {
        let app = testing::app("me-tz-invalid").await;
        testing::student(&app.state.db, 42, "Маша").await;
        app.state.db.set_user_timezone(42, "Марс").await.unwrap();

        let (status, body) = put_tz(&app, Some(42), json!({"tz": "Europe/Moscow"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"tz": "Europe/Moscow", "today": day(&app, chrono_tz::Europe::Moscow)})
        );
        assert_eq!(
            app.state.db.user_timezone(42).await.unwrap().as_deref(),
            Some("Europe/Moscow")
        );
    }

    #[tokio::test]
    async fn put_timezone_validation_and_roles() {
        let app = testing::app("me-tz-roles").await;
        testing::student(&app.state.db, 42, "Маша").await;
        testing::parent(&app.state.db, 55, "Ольга").await;

        assert_eq!(
            put_tz(&app, None, json!({"tz": "Europe/Moscow"})).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        assert_eq!(
            put_tz(&app, Some(777), json!({"tz": "Europe/Moscow"})).await,
            (StatusCode::FORBIDDEN, json!({"error": STRANGER}))
        );
        assert_eq!(
            put_tz(&app, Some(42), json!({"tz": "Марс"})).await,
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "Неверный часовой пояс"})
            )
        );
        assert_eq!(
            put_tz(&app, Some(42), json!({"tz": 42})).await,
            (StatusCode::BAD_REQUEST, json!({"error": BAD_REQUEST}))
        );

        // The tutor is accepted but nothing is written.
        let (status, body) =
            put_tz(&app, Some(TUTOR_ID), json!({"tz": "Europe/Moscow"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"tz": "UTC", "today": day(&app, chrono_tz::UTC)}));
        assert_eq!(app.state.db.user_timezone(TUTOR_ID).await.unwrap(), None);
        let (status, body) = get_me(&app, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz"], "UTC");
        assert_eq!(body["tz_set"], false);

        // A parent stores its zone just like a student.
        let (status, body) =
            put_tz(&app, Some(55), json!({"tz": "Asia/Yekaterinburg"})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({
                "tz": "Asia/Yekaterinburg",
                "today": day(&app, chrono_tz::Asia::Yekaterinburg),
            })
        );
        assert_eq!(
            app.state.db.user_timezone(55).await.unwrap().as_deref(),
            Some("Asia/Yekaterinburg")
        );
        let (status, body) = get_me(&app, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tz_set"], true);
    }

    #[tokio::test]
    async fn wrong_token_is_401() {
        let app = testing::app("me-badsig").await;
        let user = json!({"id": TUTOR_ID, "first_name": "Анна"}).to_string();
        let now = chrono::Utc::now().timestamp().to_string();
        let data = testing::sign(&[("user", &user), ("auth_date", &now)], "0:other");
        let request = Request::builder()
            .uri("/api/me")
            .header("authorization", format!("tma {data}"))
            .body(Body::empty())
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({ "error": BAD_AUTH }));
    }
}
