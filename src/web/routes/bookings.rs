//! Репетитор: проверка и запись уроков.
use crate::{
    service,
    web::{
        AppState,
        auth::Tutor,
        dto::WhoDto,
        error::ApiError,
        extract::{ApiJson, near_date},
    },
};
use axum::{Json, extract::State};
use chrono::NaiveDateTime;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct CheckBody {
    who: WhoDto,
    start: NaiveDateTime,
    weeks: u32,
}

#[derive(Deserialize)]
pub struct CreateBody {
    who: WhoDto,
    start: NaiveDateTime,
    weeks: u32,
    #[serde(default)]
    skip_taken: bool,
}

#[derive(Serialize)]
pub struct Checked {
    title: String,
    starts: Vec<NaiveDateTime>,
    free: Vec<NaiveDateTime>,
    taken: Vec<NaiveDateTime>,
    summary: String,
}

#[derive(Serialize)]
pub struct Created {
    lesson_ids: Vec<i64>,
    summary: String,
    delivered: bool,
}

pub async fn check(
    tutor: Tutor,
    ApiJson(body): ApiJson<CheckBody>,
) -> Result<Json<Checked>, ApiError> {
    let today = tutor.config.now().date_naive();
    near_date(today, body.start.date())?;
    let prepared = service::booking::prepare(
        &tutor.config,
        &tutor.db,
        body.who.into(),
        body.start,
        body.weeks,
    )
    .await??;
    Ok(Json(Checked {
        title: prepared.target.title(),
        summary: prepared.summary(),
        starts: prepared.starts,
        free: prepared.check.free,
        taken: prepared.check.taken,
    }))
}

pub async fn create(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiJson(body): ApiJson<CreateBody>,
) -> Result<Json<Created>, ApiError> {
    let today = tutor.config.now().date_naive();
    near_date(today, body.start.date())?;
    let booked = service::booking::commit(
        &state.bot,
        &tutor.config,
        &tutor.db,
        body.who.into(),
        body.start,
        body.weeks,
        body.skip_taken,
    )
    .await??;
    Ok(Json(Created {
        lesson_ids: booked.lessons.iter().map(|l| l.id).collect(),
        summary: booked.summary,
        delivered: booked.delivered,
    }))
}

#[cfg(test)]
mod tests {
    use crate::{
        models::Who,
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{
                self, CHANGED, TUTOR_ID, book, book_for, iso, second_tutor, student, tomorrow,
            },
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::TimeDelta;
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";
    #[tokio::test]
    async fn book_student_and_group() {
        let app = testing::app("bookings-book").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        let t = tomorrow(config, 10);
        let week = TimeDelta::days(7);
        book(state, Who::Student(petr.id), t + week).await;
        let router = &app.router;
        let post = |uri: &'static str, body: Value| async move {
            testing::call(router, Method::POST, uri, Some(TUTOR_ID), Some(body)).await
        };

        let who = json!({"kind": "student", "id": ivan.id});
        let body = json!({"who": who, "start": iso(t), "weeks": 2});
        let (status, checked) = post("/api/bookings/check", body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(checked["title"], "Иван");
        assert_eq!(checked["starts"], json!([iso(t), iso(t + week)]));
        assert_eq!(checked["free"], json!([iso(t)]));
        assert_eq!(checked["taken"], json!([iso(t + week)]));
        assert!(!checked["summary"].as_str().unwrap().is_empty());

        let (status, err) = post("/api/bookings", body.clone()).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(err, json!({"error": CHANGED}));
        let (_, week_body) = testing::call(
            router,
            Method::GET,
            &format!("/api/week?start={}", t.date()),
            Some(TUTOR_ID),
            None,
        )
        .await;
        let starts: Vec<&Value> = week_body["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| &l["start"])
            .collect();
        assert!(!starts.contains(&&json!(iso(t))));

        let mut skipping = body.clone();
        skipping["skip_taken"] = json!(true);
        let (status, created) = post("/api/bookings", skipping).await;
        assert_eq!(status, StatusCode::OK);
        let ids = created["lesson_ids"].as_array().unwrap();
        assert_eq!(ids.len(), 1);
        assert_eq!(created["delivered"], false);
        assert!(!created["summary"].as_str().unwrap().is_empty());
        let (_, card) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons/{}", ids[0]),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(card["lesson"]["start"], iso(t));
        assert_eq!(card["lesson"]["student_id"], ivan.id);

        let body = json!({
            "who": {"kind": "group", "id": group.id},
            "start": iso(tomorrow(config, 12)),
            "weeks": 1,
        });
        let (status, checked) = post("/api/bookings/check", body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(checked["title"], "👥 Python");
        let (status, created) = post("/api/bookings", body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(created["delivered"], true);
    }

    #[tokio::test]
    async fn booking_refusals() {
        let app = testing::app("bookings-refusals").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let router = &app.router;
        let post = |body: Value| async move {
            testing::call(
                router,
                Method::POST,
                "/api/bookings/check",
                Some(TUTOR_ID),
                Some(body),
            )
            .await
        };
        let t = iso(tomorrow(config, 10));
        let who = json!({"kind": "student", "id": ivan.id});
        let cases = [
            (
                json!({"who": {"kind": "student", "id": ivan.id + 99}, "start": t, "weeks": 1}),
                StatusCode::NOT_FOUND,
                "Ученика нет в списке",
            ),
            (
                json!({"who": {"kind": "group", "id": 999}, "start": t, "weeks": 1}),
                StatusCode::NOT_FOUND,
                "Группы нет в списке",
            ),
            (
                json!({"who": who, "start": iso(tomorrow(config, 10) - TimeDelta::days(2)), "weeks": 1}),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Это время уже прошло",
            ),
            (
                json!({"who": who, "start": t, "weeks": 27}),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Серия не длиннее 26 недель",
            ),
            (
                json!({"who": who, "start": t, "weeks": 0}),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Нечего создавать",
            ),
            (
                json!({"who": who, "start": iso(tomorrow(config, 10) + TimeDelta::days(3661)), "weeks": 1}),
                StatusCode::BAD_REQUEST,
                BAD,
            ),
        ];
        for (body, code, text) in cases {
            let (status, err) = post(body.clone()).await;
            assert_eq!((status, err), (code, json!({"error": text})), "{body}");
        }
    }

    #[tokio::test]
    async fn booking_bad_body_and_roles() {
        let app = testing::app("bookings-bad").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let router = &app.router;
        let t = iso(tomorrow(config, 10));
        let who = json!({"kind": "student", "id": ivan.id});
        let good = json!({"who": who, "start": t, "weeks": 1});
        for uri in ["/api/bookings/check", "/api/bookings"] {
            let bad = [
                None,
                Some(json!({"who": {"kind": "teacher", "id": 1}, "start": t, "weeks": 1})),
                Some(json!({"who": who, "start": t, "weeks": -1})),
                Some(json!({"who": who, "start": "bad", "weeks": 1})),
                Some(json!({"who": who, "start": t})),
            ];
            for body in bad {
                let (status, err) =
                    testing::call(router, Method::POST, uri, Some(TUTOR_ID), body.clone()).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{uri} {body:?}");
                assert_eq!(err, json!({"error": BAD}));
            }
            let (status, err) = testing::call(router, Method::POST, uri, None, None).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(err, json!({"error": NO_AUTH}));
            for user in [42, 777] {
                let (status, err) =
                    testing::call(router, Method::POST, uri, Some(user), Some(good.clone())).await;
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_eq!(err, json!({"error": TUTOR_ONLY}));
            }
        }
    }

    /// Чужой ученик и чужой урок для репетитора A неотличимы от несуществующих:
    /// тот же отказ, а запись доходит только до своего кабинета.
    #[tokio::test]
    async fn tutor_a_cannot_book_b_student() {
        let app = testing::app("bookings-two-tutors").await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);
        let boy = student(&b, 77, "Чужой").await;
        let router = &app.router;
        let post = |uri: &'static str, user: i64, body: Value| async move {
            testing::call(router, Method::POST, uri, Some(user), Some(body)).await
        };
        let start = tomorrow(&app.state.config, 10);
        let t = iso(start);
        let foreign = json!({"who": {"kind": "student", "id": boy.id}, "start": t, "weeks": 1});
        let missing = json!({"who": {"kind": "student", "id": 999_999}, "start": t, "weeks": 1});

        let refused = (
            StatusCode::NOT_FOUND,
            json!({"error": "Ученика нет в списке"}),
        );
        assert_eq!(
            post("/api/bookings/check", TUTOR_ID, foreign.clone()).await,
            refused
        );
        assert_eq!(
            post("/api/bookings/check", TUTOR_ID, missing.clone()).await,
            refused
        );
        let (status, checked) = post("/api/bookings/check", other, foreign.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(checked["title"], "Чужой");

        let lesson = book_for(&app, other, Who::Student(boy.id), start).await;
        let from = crate::service::now_utc(&app.state.config) - TimeDelta::days(30);
        let to = crate::service::now_utc(&app.state.config) + TimeDelta::days(60);
        let snapshot = |lessons: Vec<crate::models::LessonDetails>| {
            lessons
                .into_iter()
                .map(|l| (l.id, l.starts_at, l.student_id, l.group_id))
                .collect::<Vec<_>>()
        };
        let before_a = snapshot(a.lessons_between(from, to).await.unwrap());
        let before_b = snapshot(b.lessons_between(from, to).await.unwrap());
        let slots = |user: i64| async move {
            testing::call(
                router,
                Method::GET,
                &format!("/api/lessons/{lesson}/move/slots"),
                Some(user),
                None,
            )
            .await
        };
        let foreign_slots = slots(TUTOR_ID).await;
        assert_eq!(
            foreign_slots,
            testing::call(
                router,
                Method::GET,
                "/api/lessons/999999/move/slots",
                Some(TUTOR_ID),
                None
            )
            .await
        );
        assert_eq!(
            foreign_slots,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(slots(other).await.0, StatusCode::OK);

        let booked = (StatusCode::NOT_FOUND, json!({"error": "Ученика нет в списке"}));
        assert_eq!(post("/api/bookings", TUTOR_ID, foreign).await, booked);
        assert_eq!(post("/api/bookings", TUTOR_ID, missing).await, booked);
        // Отказы ничего не записали: полный набор уроков обоих кабинетов не
        // изменился, чужой урок существует только в B.
        assert_eq!(snapshot(a.lessons_between(from, to).await.unwrap()), before_a);
        assert_eq!(snapshot(b.lessons_between(from, to).await.unwrap()), before_b);
        assert!(
            a.target_lessons_from(Who::Student(boy.id), from)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(a.lesson(lesson).await.unwrap().is_none());
        assert!(b.lesson(lesson).await.unwrap().is_some());
    }
}
