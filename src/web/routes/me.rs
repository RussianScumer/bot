//! `GET /api/me`: кто вызывает и настройки расписания.
use crate::{
    bot::role::Role,
    web::{AppState, auth::Caller, error::ApiError},
};
use axum::{Json, extract::State};
use chrono::NaiveDate;
use serde::Serialize;

#[derive(Serialize)]
pub struct Me {
    role: &'static str,
    name: String,
    /// Telegram id или синтетический отрицательный id web-аккаунта.
    id: i64,
    /// Логин входа по паролю; null — вход только через Telegram.
    login: Option<String>,
    tz: &'static str,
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
    let (role, name) = match caller.role {
        Role::Tutor => ("tutor", caller.user.full_name()),
        Role::Student(student) => ("student", student.name),
        Role::Parent(parent) => ("parent", parent.name),
        Role::Stranger => unreachable!("Caller не пропускает посторонних"),
    };
    let behavior = state.config.behavior();
    Ok(Json(Me {
        role,
        name,
        id: caller.user.id,
        login: state.db.login_by_user_id(caller.user.id).await?,
        tz: behavior.timezone.name(),
        work_start: behavior.day_start.format("%H:%M").to_string(),
        work_end: behavior.day_end.format("%H:%M").to_string(),
        step_minutes: behavior.step_minutes,
        lesson_minutes: behavior.lesson_minutes,
        today: behavior.now().date_naive(),
    }))
}

#[cfg(test)]
mod tests {
    use crate::web::{
        auth::{BAD_AUTH, NO_AUTH, STRANGER},
        testing::{self, TUTOR_ID},
    };
    use axum::{
        body::Body,
        http::{Method, Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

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
        app.state.db.deactivate_parent(55).await.unwrap();
        assert_eq!(
            get(Some(55)).await,
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );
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
