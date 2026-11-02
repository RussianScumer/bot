//! Ученик: свои уроки, «не смогу прийти» и материалы.
use crate::{
    bot::role::Role,
    service::{self, now_utc},
    web::{
        AppState,
        auth::{self, Caller, StudentCaller},
        dto::LessonDto,
        error::ApiError,
        extract::ApiPath,
    },
};
use axum::{Json, extract::State};
use serde::Serialize;

#[derive(Serialize)]
pub struct MyLessons {
    lessons: Vec<LessonDto>,
}

#[derive(Serialize)]
pub struct Message {
    message: &'static str,
}

pub async fn lessons(
    State(state): State<AppState>,
    StudentCaller(student): StudentCaller,
) -> Result<Json<MyLessons>, ApiError> {
    let lessons = state
        .db
        .student_lessons_from(student.id, now_utc(&state.config))
        .await?;
    let lessons = LessonDto::load_all(&state.config, &state.db, &lessons).await?;
    Ok(Json(MyLessons { lessons }))
}

pub async fn cant_come(
    State(state): State<AppState>,
    StudentCaller(student): StudentCaller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Json<Message>, ApiError> {
    let reply =
        service::lessons::cant_come(&state.bot, &state.config, &state.db, &student, lesson_id)
            .await??;
    Ok(Json(Message {
        message: reply.message,
    }))
}

pub async fn send_materials(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Json<Message>, ApiError> {
    let student = match &caller.role {
        Role::Tutor => None,
        Role::Student(student) => Some(student),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    let reply =
        service::lessons::send_materials(&state.bot, &state.db, caller.user.id, student, lesson_id)
            .await??;
    Ok(Json(Message {
        message: reply.message,
    }))
}

#[cfg(test)]
mod tests {
    use crate::{
        config::Config,
        db::Db,
        models::{MaterialKind, Student, User, Who},
        service::{self, now_utc},
        web::{
            AppState,
            auth::{NO_AUTH, STRANGER, STUDENT_ONLY},
            testing::{self, TUTOR_ID},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::NaiveDateTime;
    use serde_json::json;

    async fn student(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User {
            id: user_id,
            username: None,
            name: name.into(),
        })
        .await
        .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    fn tomorrow(config: &Config, h: u32) -> NaiveDateTime {
        config
            .now()
            .naive_local()
            .date()
            .succ_opt()
            .unwrap()
            .and_hms_opt(h, 0, 0)
            .unwrap()
    }

    async fn book(state: &AppState, who: Who, start: NaiveDateTime) -> i64 {
        service::booking::commit(&state.bot, &state.config, &state.db, who, start, 1, false)
            .await
            .unwrap()
            .ok()
            .unwrap()
            .lessons[0]
            .id
    }

    fn iso(at: NaiveDateTime) -> String {
        at.format("%Y-%m-%dT%H:%M:%S").to_string()
    }

    #[tokio::test]
    async fn my_lists_own_and_group_lessons() {
        let app = testing::app("my-list").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let in_group = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        book(state, Who::Student(petr.id), tomorrow(config, 14)).await;
        let cancelled = book(state, Who::Student(ivan.id), tomorrow(config, 16)).await;
        state.db.cancel_lesson(cancelled).await.unwrap();
        state
            .db
            .add_material(
                own,
                MaterialKind::Text,
                None,
                Some("Читать гл. 1"),
                now_utc(config),
            )
            .await
            .unwrap();

        let (status, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        let lessons = body["lessons"].as_array().unwrap();
        assert_eq!(lessons.len(), 2);
        assert_eq!(lessons[0]["id"], own);
        assert_eq!(lessons[1]["id"], in_group);
        assert_eq!(
            lessons[0],
            json!({
                "id": own,
                "start": iso(tomorrow(config, 10)),
                "end": iso(tomorrow(config, 11)),
                "title": "Иван",
                "series_id": null,
                "status": "active",
                "student_id": ivan.id,
                "group_id": null,
                "stream_url": null,
                "materials": 1,
                "locked": null,
            })
        );
        assert_eq!(lessons[1]["title"], "👥 Python");
        assert_eq!(lessons[1]["group_id"], group.id);
        assert_eq!(lessons[1]["student_id"], json!(null));
        assert_eq!(lessons[1]["materials"], 0);
    }

    #[tokio::test]
    async fn my_roles() {
        let app = testing::app("my-roles").await;
        let get = |id| testing::call(&app.router, Method::GET, "/api/my", id, None);
        assert_eq!(
            get(None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        assert_eq!(
            get(Some(TUTOR_ID)).await,
            (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
        );
        assert_eq!(
            get(Some(777)).await,
            (StatusCode::FORBIDDEN, json!({"error": STRANGER}))
        );
        student(&app.state.db, 42, "Иван").await;
        assert_eq!(
            get(Some(42)).await,
            (StatusCode::OK, json!({"lessons": []}))
        );
    }

    #[tokio::test]
    async fn cant_come_endpoint() {
        let app = testing::app("my-cant-come").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let router = &app.router;
        let post = |uri: String, id| async move {
            testing::call(router, Method::POST, &uri, id, None).await
        };

        assert_eq!(
            post(format!("/api/lessons/{own}/cant-come"), Some(42)).await,
            (
                StatusCode::OK,
                json!({"message": "Не удалось передать сообщение, напишите репетитору сами"})
            )
        );
        let not_found = (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}));
        assert_eq!(
            post(format!("/api/lessons/{foreign}/cant-come"), Some(42)).await,
            not_found
        );
        assert_eq!(
            post(format!("/api/lessons/{}/cant-come", own + 1000), Some(42)).await,
            not_found
        );
        assert_eq!(
            post(format!("/api/lessons/{own}/cant-come"), Some(TUTOR_ID)).await,
            (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
        );
        assert_eq!(
            post("/api/lessons/abc/cant-come".into(), Some(42)).await,
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );
        assert_eq!(
            post("/api/lessons/abc/cant-come".into(), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        state.db.cancel_lesson(own).await.unwrap();
        assert_eq!(
            post(format!("/api/lessons/{own}/cant-come"), Some(42)).await,
            (
                StatusCode::CONFLICT,
                json!({"error": "Этот урок уже прошёл или отменён"})
            )
        );
    }

    #[tokio::test]
    async fn send_materials_endpoint() {
        let app = testing::app("my-materials").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let router = &app.router;
        let post = |uri: String, id| async move {
            testing::call(router, Method::POST, &uri, id, None).await
        };
        let send = |id: i64| format!("/api/lessons/{id}/materials/send");

        assert_eq!(
            post(send(own), Some(42)).await,
            (StatusCode::NOT_FOUND, json!({"error": "Материалов нет"}))
        );
        for id in [own, foreign] {
            state
                .db
                .add_material(id, MaterialKind::Text, None, Some("Текст"), now_utc(config))
                .await
                .unwrap();
        }
        let sent = (
            StatusCode::OK,
            json!({"message": "Не все материалы удалось отправить"}),
        );
        let not_found = (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}));
        assert_eq!(post(send(own), Some(42)).await, sent);
        assert_eq!(post(send(foreign), Some(42)).await, not_found);
        assert_eq!(post(send(foreign), Some(TUTOR_ID)).await, sent);
        assert_eq!(post(send(own + 1000), Some(TUTOR_ID)).await, not_found);
        assert_eq!(
            post(send(own), Some(777)).await,
            (StatusCode::FORBIDDEN, json!({"error": STRANGER}))
        );
        assert_eq!(
            post("/api/lessons/x/materials/send".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );
    }
}
