//! Репетитор: неделя и карточка урока.
use crate::{
    schedule::week_start,
    service::{self, Refusal},
    web::{
        AppState,
        auth::Tutor,
        dto::LessonDto,
        error::ApiError,
        extract::{ApiPath, ApiQuery, near_date},
    },
};
use axum::{Json, extract::State};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct WeekQuery {
    start: Option<NaiveDate>,
}

#[derive(Serialize)]
pub struct Week {
    monday: NaiveDate,
    today: NaiveDate,
    lessons: Vec<LessonDto>,
}

#[derive(Serialize)]
pub struct Card {
    lesson: LessonDto,
    members: Vec<String>,
}

pub async fn week(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiQuery(query): ApiQuery<WeekQuery>,
) -> Result<Json<Week>, ApiError> {
    let today = state.config.now().date_naive();
    let monday = week_start(near_date(today, query.start.unwrap_or(today))?);
    let lessons = service::week_lessons(&state.config, &state.db, monday).await?;
    let lessons = LessonDto::load_all(&state.config, &state.db, &lessons).await?;
    Ok(Json(Week {
        monday,
        today,
        lessons,
    }))
}

pub async fn lesson(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Card>, ApiError> {
    let Some(lesson) = state.db.lesson(id).await? else {
        return Err(Refusal::NotFound("Урок не найден").into());
    };
    let members = match lesson.group_id {
        Some(group_id) => service::member_names(&state.db, group_id).await?,
        None => Vec::new(),
    };
    let lesson = LessonDto::load(&state.config, &state.db, &lesson).await?;
    Ok(Json(Card { lesson, members }))
}

#[cfg(test)]
mod tests {
    use crate::{
        models::Who,
        schedule::week_start,
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, TUTOR_ID, book, iso, student, tomorrow},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::TimeDelta;
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";

    fn ids(body: &Value) -> Vec<i64> {
        body["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_i64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn week_lists_lessons() {
        let app = testing::app("lessons-week").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let in_group = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let cancelled = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        state.db.cancel_lesson(cancelled).await.unwrap();
        let later = book(
            state,
            Who::Student(ivan.id),
            tomorrow(config, 10) + TimeDelta::days(7),
        )
        .await;

        let day = tomorrow(config, 10).date();
        let today = config.now().date_naive();
        let router = &app.router;
        let get = |uri: String| async move {
            testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await
        };

        let (status, body) = get(format!("/api/week?start={day}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["monday"], week_start(day).to_string());
        assert_eq!(body["today"], today.to_string());
        assert_eq!(ids(&body), [own, in_group]);
        assert_eq!(
            body["lessons"][0],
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
                "materials": 0,
                "locked": null,
            })
        );

        let (status, body) = get("/api/week".into()).await;
        assert_eq!(status, StatusCode::OK);
        let expected = if week_start(today) == week_start(day) {
            vec![own, in_group]
        } else {
            vec![]
        };
        assert_eq!(ids(&body), expected);

        let (status, body) = get(format!("/api/week?start={}", day + TimeDelta::days(7))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&body), [later]);
    }

    #[tokio::test]
    async fn week_bad_query_and_roles() {
        let app = testing::app("lessons-week-roles").await;
        student(&app.state.db, 42, "Иван").await;
        let today = app.state.config.now().date_naive();
        let router = &app.router;
        let get = |uri: String, id| async move {
            testing::call(router, Method::GET, &uri, id, None).await
        };
        let bad = (StatusCode::BAD_REQUEST, json!({"error": BAD}));

        assert_eq!(get("/api/week?start=bad".into(), Some(TUTOR_ID)).await, bad);
        let far = today + TimeDelta::days(3661);
        assert_eq!(
            get(format!("/api/week?start={far}"), Some(TUTOR_ID)).await,
            bad
        );
        let edge = today + TimeDelta::days(3660);
        let (status, _) = get(format!("/api/week?start={edge}"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            get("/api/week?start=bad".into(), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        for uri in ["/api/lessons/abc", "/api/lessons/abc/move/slots"] {
            assert_eq!(
                get(uri.into(), None).await,
                (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
            );
        }
        assert_eq!(
            get("/api/week".into(), Some(42)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        assert_eq!(
            get("/api/week".into(), Some(777)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
    }

    #[tokio::test]
    async fn lesson_card() {
        let app = testing::app("lessons-card").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let in_group = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let cancelled = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        state.db.cancel_lesson(cancelled).await.unwrap();
        state.db.deactivate_student(43).await.unwrap();
        let router = &app.router;
        let get = |uri: String, id| async move {
            testing::call(router, Method::GET, &uri, id, None).await
        };

        let (status, body) = get(format!("/api/lessons/{own}"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["members"], json!([]));
        assert_eq!(
            body["lesson"],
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
                "materials": 0,
                "locked": null,
            })
        );
        let (status, body) = get(format!("/api/lessons/{in_group}"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["members"], json!(["Иван"]));
        let (status, body) = get(format!("/api/lessons/{cancelled}"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["status"], "cancelled");
        assert_eq!(body["lesson"]["locked"], "Урок отменён");
        assert_eq!(
            get(format!("/api/lessons/{}", own + 1000), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(
            get("/api/lessons/abc".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, json!({"error": BAD}))
        );
        assert_eq!(
            get(format!("/api/lessons/{own}"), Some(42)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
    }
}
