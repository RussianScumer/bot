//! Ученик: свои уроки, «не смогу прийти», материалы и ДЗ.
use crate::{
    bot::role::Role,
    db::ViewerId,
    service::{self, Refusal, now_utc},
    web::{
        AppState,
        auth::{self, Caller, StudentCaller},
        dto::{LessonDto, PaymentsBanner, ViewerTz},
        error::ApiError,
        extract::ApiPath,
    },
};
use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Serialize;

#[derive(Serialize)]
pub struct MyLessons {
    lessons: Vec<LessonDto>,
}

#[derive(Serialize)]
pub struct Message {
    message: &'static str,
}

pub async fn lessons(caller: StudentCaller) -> Result<Json<MyLessons>, ApiError> {
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    let lessons = caller
        .db
        .student_lessons_from(caller.student.id, now_utc(&caller.config))
        .await?;
    let lessons = LessonDto::load_all_in(
        viewer.tz,
        &caller.config,
        &caller.db,
        &lessons,
        Some(&caller.student),
    )
    .await?;
    Ok(Json(MyLessons { lessons }))
}

/// Один урок ученика в любом статусе и в любое время: прошедший или идущий
/// урок тоже открывается. Чужой урок выглядит как 404, чтобы не раскрывать его.
pub async fn lesson(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<LessonDto>, ApiError> {
    let Some(lesson) = caller.db.lesson(id).await? else {
        return Err(Refusal::NotFound("Урок не найден").into());
    };
    if !caller.db.lesson_recipients(id).await?.contains(&caller.student.user_id) {
        return Err(Refusal::NotFound("Урок не найден").into());
    }
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    let dto = LessonDto::load_in(
        viewer.tz,
        &caller.config,
        &caller.db,
        &lesson,
        Some(&caller.student),
    )
    .await?;
    Ok(Json(dto))
}

/// Баннер оплат ученика: последний неоплаченный счёт, реквизиты и «чек отправлен».
pub async fn payments(caller: StudentCaller) -> Result<Json<PaymentsBanner>, ApiError> {
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    let banner = service::payments::banner(&caller.db, caller.student.id).await?;
    Ok(Json(PaymentsBanner::load_in(viewer.tz, &caller.db, banner).await?))
}

pub async fn cant_come(
    State(state): State<AppState>,
    caller: StudentCaller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Json<Message>, ApiError> {
    let reply = service::lessons::cant_come(
        &state.bot,
        &caller.config,
        &caller.db,
        &caller.student,
        lesson_id,
    )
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
        Role::Parent(_) => return Err(ApiError::Forbidden(auth::PARENT_READ_ONLY)),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    let reply = service::lessons::send_materials(
        &state.bot,
        &caller.config,
        &caller.db,
        caller.user.id,
        student,
        lesson_id,
    )
    .await??;
    Ok(Json(Message {
        message: reply.message,
    }))
}

pub async fn send_homework(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Json<Message>, ApiError> {
    let student = match &caller.role {
        Role::Tutor => None,
        Role::Student(student) => Some(student),
        Role::Parent(_) => return Err(ApiError::Forbidden(auth::PARENT_READ_ONLY)),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    let reply = service::homework::send_homework(
        &state.bot,
        &caller.config,
        &caller.db,
        caller.user.id,
        student,
        lesson_id,
    )
    .await??;
    Ok(Json(Message {
        message: reply.message,
    }))
}

pub async fn submit_homework(
    caller: StudentCaller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::homework::start_submission(&caller.config, &caller.db, &caller.student, lesson_id)
        .await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Ученик отмечает сдачу задания на доске; повтор отвечает «Уже отмечено».
pub async fn submit_board(
    State(state): State<AppState>,
    caller: StudentCaller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Json<Message>, ApiError> {
    let reply = service::homework::submit_on_board(
        &state.bot,
        &caller.config,
        &caller.db,
        &caller.student,
        lesson_id,
    )
    .await??;
    Ok(Json(Message {
        message: reply.message,
    }))
}

/// «Готово» по роли: репетитор заканчивает черновик задания (204),
/// ученик сдаёт работы (200 с сообщением, как раньше).
pub async fn finish_homework(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Response, ApiError> {
    match &caller.role {
        Role::Tutor => {
            service::homework::finish_homework(
                &state.bot,
                &caller.config,
                &caller.db,
                lesson_id,
            )
            .await??;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Role::Student(student) => {
            let reply = service::homework::finish_submission(
                &state.bot,
                &caller.config,
                &caller.db,
                student,
                lesson_id,
            )
            .await??;
            Ok(Json(Message {
                message: reply.message,
            })
            .into_response())
        }
        Role::Parent(_) => Err(ApiError::Forbidden(auth::PARENT_READ_ONLY)),
        Role::Stranger => Err(ApiError::Forbidden(auth::STRANGER)),
    }
}

pub async fn send_works(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(lesson_id): ApiPath<i64>,
) -> Result<Json<Message>, ApiError> {
    let student = match &caller.role {
        Role::Tutor => None,
        Role::Student(student) => Some(student),
        Role::Parent(_) => return Err(ApiError::Forbidden(auth::PARENT_READ_ONLY)),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    let reply = service::homework::send_works(
        &state.bot,
        &caller.config,
        &caller.db,
        caller.user.id,
        student,
        lesson_id,
    )
    .await??;
    Ok(Json(Message {
        message: reply.message,
    }))
}

#[cfg(test)]
mod tests {
    use crate::{
        db::{Booking, PaymentPatch, UtcInterval},
        models::{DraftKind, MaterialKind, ReceiptRole, Who},
        service::now_utc,
        web::{
            auth::{NO_AUTH, PARENT_READ_ONLY, STRANGER, STUDENT_ONLY},
            dto::local,
            testing::{self, book_for, second_tutor, TUTOR_ID, book, iso, student, tomorrow},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::TimeDelta;
    use serde_json::{Value, json};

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
                "board_url": null,
                "attendance": null,
                "materials": 1,
                "homework": 0,
                "homework_due": null,
                "homework_submitted": false,
                "works": 0,
                "tests": 0,
                "payment_status": "no_invoices",
                "locked": null,
            })
        );
        assert_eq!(lessons[1]["title"], "👥 Python");
        assert_eq!(lessons[1]["group_id"], group.id);
        assert_eq!(lessons[1]["student_id"], json!(null));
        assert_eq!(lessons[1]["materials"], 0);
    }

    #[tokio::test]
    async fn my_lessons_and_payments_use_viewer_zone() {
        let app = testing::app("my-viewer-zone").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 19)).await;
        let lesson = state.db.lesson(id).await.unwrap().unwrap();
        let fixed_at = "2026-11-03T17:00:00Z".parse::<chrono::DateTime<chrono::Utc>>().unwrap();
        let p = state
            .db
            .add_payment(
                ivan.id,
                None,
                None,
                4,
                6000,
                chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(),
                fixed_at,
            )
            .await
            .unwrap();

        // No stored zone: the tutor-zone fallback, as before.
        let (_, body) = testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(body["lessons"][0]["start"], iso(config.local(lesson.starts_at)));
        let (_, body) =
            testing::call(&app.router, Method::GET, "/api/my/payments", Some(42), None).await;
        assert_eq!(body["payment"]["created_at"], iso(config.local(p.created_at)));

        state.db.set_user_timezone(42, "Asia/Vladivostok").await.unwrap();
        let tz = chrono_tz::Asia::Vladivostok;
        let (_, body) = testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        let viewer_lesson = &body["lessons"][0];
        assert_eq!(viewer_lesson["start"], iso(local(tz, lesson.starts_at)));
        assert_eq!(viewer_lesson["end"], iso(local(tz, lesson.ends_at)));
        assert_ne!(viewer_lesson["start"], iso(config.local(lesson.starts_at)));
        let (_, body) =
            testing::call(&app.router, Method::GET, "/api/my/payments", Some(42), None).await;
        assert_eq!(body["payment"]["created_at"], "2026-11-04T03:00:00");
        assert_eq!(body["payment"]["created_at"], iso(local(tz, p.created_at)));
        assert_eq!(body["payment"]["due"], "2026-12-15");
    }

    #[tokio::test]
    async fn my_upcoming_uses_instant_not_viewer_midnight() {
        let app = testing::app("my-viewer-upcoming").await;
        let state = &app.state;
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.set_user_timezone(42, "Asia/Vladivostok").await.unwrap();
        let now = chrono::Utc::now();
        let past = UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1));
        let future = UtcInterval::new(now + TimeDelta::hours(1), now + TimeDelta::hours(2));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[past, future])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let past_id = lessons[0].id;
        let future_id = lessons[1].id;

        let (status, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<i64> = body["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [future_id]);
        assert!(!ids.contains(&past_id));
    }

    #[tokio::test]
    async fn my_lesson_detail_opens_past_and_ongoing() {
        let app = testing::app("my-lesson-detail").await;
        let state = &app.state;
        let ivan = student(&state.db, 42, "Иван").await;
        student(&state.db, 43, "Пётр").await;
        let now = chrono::Utc::now();
        let past = UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1));
        let ongoing = UtcInterval::new(now - TimeDelta::minutes(30), now + TimeDelta::minutes(30));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[past, ongoing])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        // Прошедший и идущий уроки не попадают в ленту предстоящих…
        let (status, feed) =
            testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(feed["lessons"].as_array().unwrap().is_empty());

        // …но открываются точечным запросом.
        for lesson in &lessons {
            let (status, body) = testing::call(
                &app.router,
                Method::GET,
                &format!("/api/my/lessons/{}", lesson.id),
                Some(42),
                None,
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["id"], lesson.id);
        }

        let not_found = (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}));
        // Чужой ученик не видит урок.
        assert_eq!(
            testing::call(
                &app.router,
                Method::GET,
                &format!("/api/my/lessons/{}", lessons[0].id),
                Some(43),
                None,
            )
            .await,
            not_found
        );
        // Неизвестный урок — тот же 404.
        assert_eq!(
            testing::call(
                &app.router,
                Method::GET,
                &format!("/api/my/lessons/{}", lessons[0].id + 1000),
                Some(42),
                None,
            )
            .await,
            not_found
        );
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
                .add_material(id, MaterialKind::Text, None, None, Some("Текст"), now_utc(config))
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

    #[tokio::test]
    async fn homework_send() {
        let app = testing::app("my-homework-send").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let router = &app.router;
        let post = |uri: String, id| async move {
            testing::call(router, Method::POST, &uri, id, None).await
        };
        let send = |id: i64| format!("/api/lessons/{id}/homework/send");

        assert_eq!(
            post(send(own), Some(42)).await,
            (StatusCode::NOT_FOUND, json!({"error": "Задания нет"}))
        );
        for id in [own, foreign] {
            state
                .db
                .add_homework(
                    id,
                    MaterialKind::Text,
                    None,
                    Some("Читать гл. 1"),
                    now_utc(config),
                )
                .await
                .unwrap();
        }
        let sent = (
            StatusCode::OK,
            json!({"message": "Не всё задание удалось отправить"}),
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
            post("/api/lessons/x/homework/send".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );

        // Прошедший урок разрешён: задание можно получить и после урока.
        let now = chrono::Utc::now();
        let past = UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let late = lessons[0].id;
        state
            .db
            .add_homework(late, MaterialKind::Text, None, Some("После урока"), now)
            .await
            .unwrap();
        assert_eq!(post(send(late), Some(42)).await, sent);
    }

    #[tokio::test]
    async fn homework_submit_finish() {
        let app = testing::app("my-homework-submit").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let router = &app.router;
        let post = |uri: String, id| async move {
            testing::call(router, Method::POST, &uri, id, None).await
        };
        let submit = |id: i64| format!("/api/lessons/{id}/homework/submit");
        let finish = |id: i64| format!("/api/lessons/{id}/homework/finish");
        let not_found = (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}));

        assert_eq!(
            post(submit(own), Some(42)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.draft(42, chrono::Utc::now()).await.unwrap(),
            Some((own, DraftKind::Submission))
        );
        assert_eq!(post(submit(foreign), Some(42)).await, not_found);
        assert_eq!(post(submit(own + 1000), Some(42)).await, not_found);
        assert_eq!(
            post(submit(own), Some(TUTOR_ID)).await,
            (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
        );
        assert_eq!(
            post(submit(own), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        assert_eq!(
            post("/api/lessons/abc/homework/submit".into(), Some(42)).await,
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );

        // «Готово» без работ: черновик стёрт, репетитору ничего не уходит.
        assert_eq!(
            post(finish(own), Some(42)).await,
            (
                StatusCode::OK,
                json!({"message": "Вы ничего не прикрепили"})
            )
        );
        assert_eq!(state.db.draft(42, chrono::Utc::now()).await.unwrap(), None);

        assert_eq!(
            post(submit(own), Some(42)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        state
            .db
            .add_work(
                own,
                ivan.id,
                MaterialKind::Text,
                None,
                Some("Решение"),
                now_utc(config),
            )
            .await
            .unwrap();
        assert_eq!(
            post(finish(own), Some(42)).await,
            (
                StatusCode::OK,
                json!({"message": "Работы отправлены репетитору"})
            )
        );
        assert_eq!(state.db.draft(42, chrono::Utc::now()).await.unwrap(), None);

        state.db.cancel_lesson(own).await.unwrap();
        let cancelled = (StatusCode::CONFLICT, json!({"error": "Урок отменён"}));
        assert_eq!(post(submit(own), Some(42)).await, cancelled);
        assert_eq!(post(finish(own), Some(42)).await, cancelled);
    }

    #[tokio::test]
    async fn board_submit_route() {
        let app = testing::app("my-board-submit").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let plain = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        state
            .db
            .add_homework(
                own,
                MaterialKind::Board,
                None,
                Some("Сделать на доске"),
                now_utc(config),
            )
            .await
            .unwrap();
        state
            .db
            .add_homework(
                plain,
                MaterialKind::Text,
                None,
                Some("Читать"),
                now_utc(config),
            )
            .await
            .unwrap();
        let router = &app.router;
        let post = |id: i64, user: Option<i64>| async move {
            testing::call(
                router,
                Method::POST,
                &format!("/api/lessons/{id}/homework/board/submit"),
                user,
                None,
            )
            .await
        };

        // Первая сдача отмечается, повтор отвечает «Уже отмечено».
        assert_eq!(
            post(own, Some(42)).await,
            (
                StatusCode::OK,
                json!({"message": "Отмечено: ДЗ сдано"})
            )
        );
        assert!(state.db.submission(own, ivan.id).await.unwrap().is_some());
        assert_eq!(
            post(own, Some(42)).await,
            (StatusCode::OK, json!({"message": "Уже отмечено"}))
        );
        assert_eq!(
            post(foreign, Some(42)).await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(
            post(plain, Some(42)).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "Задание на доске не задано"})
            )
        );
        assert_eq!(
            post(own, Some(TUTOR_ID)).await,
            (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
        );
        assert_eq!(
            post(own, None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        assert_eq!(
            post(own + 1000, Some(42)).await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                "/api/lessons/abc/homework/board/submit",
                Some(42),
                None
            )
            .await,
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );
    }

    #[tokio::test]
    async fn homework_works_send() {
        let app = testing::app("my-homework-works").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let router = &app.router;
        let post = |uri: String, id| async move {
            testing::call(router, Method::POST, &uri, id, None).await
        };
        let send = |id: i64| format!("/api/lessons/{id}/homework/works/send");

        let empty = (StatusCode::NOT_FOUND, json!({"error": "Работ нет"}));
        assert_eq!(post(send(own), Some(42)).await, empty);
        assert_eq!(post(send(own), Some(TUTOR_ID)).await, empty);
        state
            .db
            .add_work(
                own,
                ivan.id,
                MaterialKind::Text,
                None,
                Some("Решение"),
                now_utc(config),
            )
            .await
            .unwrap();
        let sent = (
            StatusCode::OK,
            json!({"message": "Не все работы удалось отправить"}),
        );
        assert_eq!(post(send(own), Some(42)).await, sent);
        assert_eq!(post(send(own), Some(TUTOR_ID)).await, sent);
        assert_eq!(
            post(send(foreign), Some(42)).await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(
            post(send(own), Some(777)).await,
            (StatusCode::FORBIDDEN, json!({"error": STRANGER}))
        );
        assert_eq!(
            post("/api/lessons/x/homework/works/send".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );
    }

    #[tokio::test]
    async fn homework_group_and_counters() {
        let app = testing::app("my-homework-group").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let id = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        for text in ["Читать гл. 1", "Читать гл. 2"] {
            state
                .db
                .add_homework(id, MaterialKind::Text, None, Some(text), now_utc(config))
                .await
                .unwrap();
        }
        for (pupil, text) in [(&ivan, "Решение Ивана"), (&petr, "Решение Петра")]
        {
            state
                .db
                .add_work(
                    id,
                    pupil.id,
                    MaterialKind::Text,
                    None,
                    Some(text),
                    now_utc(config),
                )
                .await
                .unwrap();
        }

        // Ученику — счётчик его работ, репетитору — всех.
        let (status, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        let lessons = body["lessons"].as_array().unwrap();
        assert_eq!(lessons.len(), 1);
        assert_eq!(lessons[0]["id"], id);
        assert_eq!(lessons[0]["homework"], 2);
        assert_eq!(lessons[0]["works"], 1);
        let (status, body) = testing::call(
            &app.router,
            Method::GET,
            &format!("/api/lessons/{id}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["homework"], 2);
        assert_eq!(body["lesson"]["works"], 2);

        // Ученику уходят только его работы, репетитору — все.
        let router = &app.router;
        let post = |uri: String, user| async move {
            testing::call(router, Method::POST, &uri, user, None).await
        };
        let uri = format!("/api/lessons/{id}/homework/works/send");
        let sent = (
            StatusCode::OK,
            json!({"message": "Не все работы удалось отправить"}),
        );
        assert_eq!(post(uri.clone(), Some(42)).await, sent);
        assert_eq!(post(uri, Some(TUTOR_ID)).await, sent);
        assert_eq!(state.db.student_work_count(id, ivan.id).await.unwrap(), 1);
        assert_eq!(state.db.student_work_count(id, petr.id).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn my_payments() {
        let app = testing::app("my-payments").await;
        let (state, config) = (&app.state, &app.state.config);
        let get = |id| testing::call(&app.router, Method::GET, "/api/my/payments", id, None);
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
        let ivan = student(&state.db, 42, "Иван").await;
        assert_eq!(
            get(Some(42)).await,
            (
                StatusCode::OK,
                json!({"payment": null, "details": {"phone": null, "qr_url": null},
                    "receipt_sent": false})
            )
        );
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p1 = state.db.add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config)).await.unwrap();
        let p2 = state.db.add_payment(ivan.id, None, None, 1, 1500, due, now_utc(config)).await.unwrap();
        // Баннер — последний неоплаченный, точная форма.
        assert_eq!(
            get(Some(42)).await,
            (StatusCode::OK, json!({"payment": {
                "id": p2.id, "student_id": ivan.id, "series_id": null,
                "lesson_id": null,
                "lessons": 1, "amount": 1500, "due": "2026-12-15",
                "paid": false, "paid_at": null,
                "created_at": iso(config.local(p2.created_at)),
                "remaining": 1, "receipt_count": 0,
            }, "details": {"phone": null, "qr_url": null}, "receipt_sent": false}))
        );
        // Оплата последнего возвращает баннеру предыдущий долг.
        state
            .db
            .update_payment(p2.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(Some(42)).await;
        assert_eq!(body["payment"]["id"], p1.id);
        // Все оплачены — баннера нет.
        state
            .db
            .update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now_utc(config))
            .await
            .unwrap();
        assert_eq!(
            get(Some(42)).await,
            (
                StatusCode::OK,
                json!({"payment": null, "details": {"phone": null, "qr_url": null},
                    "receipt_sent": false})
            )
        );
    }

    #[tokio::test]
    async fn parent_rejections() {
        let app = testing::app("my-parent").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        testing::parent(&state.db, 55, "Ольга").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let router = &app.router;
        let call = |method: Method, uri: String| async move {
            testing::call(router, method, &uri, Some(55), None).await
        };
        let student_only = (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}));
        let read_only = (StatusCode::FORBIDDEN, json!({"error": PARENT_READ_ONLY}));
        assert_eq!(call(Method::GET, "/api/my".into()).await, student_only);
        assert_eq!(call(Method::GET, "/api/my/payments".into()).await, student_only);
        assert_eq!(
            call(Method::POST, format!("/api/lessons/{id}/cant-come")).await,
            student_only
        );
        assert_eq!(
            call(Method::POST, format!("/api/lessons/{id}/homework/submit")).await,
            student_only
        );
        assert_eq!(
            call(Method::POST, format!("/api/lessons/{id}/materials/send")).await,
            read_only
        );
        assert_eq!(
            call(Method::POST, format!("/api/lessons/{id}/homework/send")).await,
            read_only
        );
        assert_eq!(
            call(Method::POST, format!("/api/lessons/{id}/homework/finish")).await,
            read_only
        );
        assert_eq!(
            call(Method::POST, format!("/api/lessons/{id}/homework/works/send")).await,
            read_only
        );
    }

    #[tokio::test]
    async fn my_payments_details_and_receipts() {
        let app = testing::app("my-payments-banner").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let get = |id| testing::call(&app.router, Method::GET, "/api/my/payments", id, None);
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let empty_details = json!({"phone": null, "qr_url": null});

        // Долгов нет: счёта нет, реквизиты пусты, чек не отправлен.
        assert_eq!(
            get(Some(42)).await,
            (
                StatusCode::OK,
                json!({"payment": null, "details": empty_details.clone(),
                    "receipt_sent": false})
            )
        );
        let p1 = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        assert_eq!(
            get(Some(42)).await,
            (
                StatusCode::OK,
                json!({"payment": {
                    "id": p1.id, "student_id": ivan.id, "series_id": null,
                    "lesson_id": null,
                    "lessons": 4, "amount": 6000, "due": "2026-12-15",
                    "paid": false, "paid_at": null,
                    "created_at": iso(config.local(p1.created_at)),
                    "remaining": 4, "receipt_count": 0,
                }, "details": empty_details.clone(), "receipt_sent": false})
            )
        );
        // Чек на счёт: «отправлен» и счётчик растут, форма счёта та же.
        state
            .db
            .add_receipt(p1.id, "rand1", "check.png", "image/png", 10,
                ReceiptRole::Student, ivan.user_id, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(Some(42)).await;
        assert_eq!(body["receipt_sent"], true);
        assert_eq!(body["payment"]["receipt_count"], 1);
        state
            .db
            .add_receipt(p1.id, "rand2", "check2.png", "image/png", 10,
                ReceiptRole::Student, ivan.user_id, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(Some(42)).await;
        assert_eq!(body["receipt_sent"], true);
        assert_eq!(body["payment"]["receipt_count"], 2);
        // Реквизиты репетитора отдаются как есть (строка QR без файла на диске).
        state.db.set_payment_phone(Some("+7 999 123-45-67")).await.unwrap();
        state.db.set_payment_qr("rand", "qr.png", "image/png", 10).await.unwrap();
        let (_, body) = get(Some(42)).await;
        assert_eq!(
            body["details"],
            json!({"phone": "+7 999 123-45-67", "qr_url": "/api/payment-settings/qr"})
        );
        // Оплата убирает счёт из баннера; чеки по нему не дают «отправлен».
        state
            .db
            .update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() },
                now_utc(config))
            .await
            .unwrap();
        assert_eq!(
            get(Some(42)).await,
            (
                StatusCode::OK,
                json!({"payment": null,
                    "details": {"phone": "+7 999 123-45-67",
                        "qr_url": "/api/payment-settings/qr"},
                    "receipt_sent": false})
            )
        );
        // Новый долг показывается с нулём чеков, чеки прошлого счёта не считаются.
        let p2 = state
            .db
            .add_payment(ivan.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(Some(42)).await;
        assert_eq!(body["payment"]["id"], p2.id);
        assert_eq!(body["receipt_sent"], false);
        assert_eq!(body["payment"]["receipt_count"], 0);
        // Родителю баннер недоступен.
        testing::parent(&state.db, 55, "Ольга").await;
        assert_eq!(
            get(Some(55)).await,
            (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
        );
    }

    fn listed_lessons(body: &Value) -> Vec<i64> {
        body["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|lesson| lesson["id"].as_i64().unwrap())
            .collect()
    }

    #[tokio::test]
    async fn student_a_cannot_read_b_lesson() {
        let app = testing::app("my-two-tutors").await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);
        let ivan = student(&a, 42, "Иван").await;
        let peter = student(&b, 77, "Пётр").await;
        let start = tomorrow(&app.state.config, 10);
        let a_lesson = book_for(&app, TUTOR_ID, Who::Student(ivan.id), start).await;
        let b_lesson =
            book_for(&app, other, Who::Student(peter.id), start + TimeDelta::hours(2)).await;

        let (_, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(listed_lessons(&body), [a_lesson]);
        let (_, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(77), None).await;
        assert_eq!(listed_lessons(&body), [b_lesson]);

        let not_found = (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}));
        assert_eq!(
            testing::call(
                &app.router,
                Method::GET,
                &format!("/api/my/lessons/{b_lesson}"),
                Some(42),
                None,
            )
            .await,
            not_found
        );
        assert_eq!(
            testing::call(
                &app.router,
                Method::GET,
                "/api/my/lessons/999999",
                Some(42),
                None,
            )
            .await,
            not_found
        );

        let config_a = app.state.configs.get(&a).await.unwrap();
        let config_b = app.state.configs.get(&b).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let a_payment = a
            .add_payment(ivan.id, None, None, 1, 1000, due, now_utc(&config_a))
            .await
            .unwrap();
        let b_payment = b
            .add_payment(peter.id, None, None, 1, 500, due, now_utc(&config_b))
            .await
            .unwrap();
        let (_, body) = testing::call(
            &app.router,
            Method::GET,
            "/api/my/payments",
            Some(42),
            None,
        )
        .await;
        assert_eq!(body["payment"]["id"], a_payment.id);
        let (_, body) = testing::call(
            &app.router,
            Method::GET,
            "/api/my/payments",
            Some(77),
            None,
        )
        .await;
        assert_eq!(body["payment"]["id"], b_payment.id);
    }

    #[tokio::test]
    async fn user_with_two_memberships_uses_active_tutor() {
        let app = testing::app("my-two-memberships").await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);
        let first = student(&a, 44, "Оба").await;
        let second = student(&b, 44, "Оба").await;
        let start = tomorrow(&app.state.config, 10);
        let a_lesson = book_for(&app, TUTOR_ID, Who::Student(first.id), start).await;
        let b_lesson = book_for(&app, other, Who::Student(second.id), start).await;

        app.state.db.set_active_tutor(44, other).await.unwrap();
        let (_, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(44), None).await;
        assert_eq!(listed_lessons(&body), [b_lesson]);

        app.state.db.set_active_tutor(44, TUTOR_ID).await.unwrap();
        let (_, body) =
            testing::call(&app.router, Method::GET, "/api/my", Some(44), None).await;
        assert_eq!(listed_lessons(&body), [a_lesson]);
    }
}
