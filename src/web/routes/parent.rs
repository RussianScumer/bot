//! Родитель: чтение о своих детях — уроки, ДЗ, тесты, заметки и баннер оплат.
//! Единственная запись родителя — загрузка чека (`routes::receipts`).
use crate::{
    config::Config,
    db::ViewerId,
    models::Student,
    service::{self, Refusal},
    web::{
        auth::ParentCaller,
        dto::{local, LessonDto, PaymentsBanner, ViewerTz},
        error::ApiError,
        extract::{ApiPath, ApiQuery, near_date},
    },
};
use super::{
    files::{FileItem, WorkItem},
    people::{ChildDto, CommentDto},
    tests::AssignmentDto,
};
use axum::Json;
use chrono::{DateTime, NaiveDate, NaiveTime, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};

#[derive(Serialize)]
pub struct Children {
    children: Vec<ChildDto>,
}

#[derive(Serialize)]
pub struct ParentLessons {
    lessons: Vec<LessonDto>,
}

/// Урок с заданием и работами ребёнка: карточка ДЗ родителя.
#[derive(Serialize)]
pub struct HomeworkItem {
    lesson: LessonDto,
    homework: Vec<FileItem>,
    works: Vec<WorkItem>,
}

#[derive(Serialize)]
pub struct ParentHomework {
    items: Vec<HomeworkItem>,
}

#[derive(Serialize)]
pub struct ParentTests {
    tests: Vec<AssignmentDto>,
}

/// Обёртка ленты: та же форма, что у репетиторского списка заметок.
#[derive(Serialize)]
pub struct ChildComments {
    comments: Vec<CommentDto>,
}

#[derive(Deserialize)]
pub struct FromQuery {
    from: Option<NaiveDate>,
}

/// Ребёнок должен быть привязан к вызывающему родителю и активен;
/// чужой или несуществующий выглядит как 404.
async fn child(caller: &ParentCaller, id: i64) -> Result<Student, ApiError> {
    caller
        .db
        .children_of_parent(caller.parent.id)
        .await?
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| Refusal::NotFound("Ученик не найден").into())
}

/// Start of `date` in the viewer's zone as a UTC instant. A DST jump can erase
/// midnight; take the first instant after the gap instead of failing the default.
fn day_start(tz: Tz, date: NaiveDate) -> Result<DateTime<Utc>, ApiError> {
    let naive = date.and_time(NaiveTime::MIN);
    tz.from_local_datetime(&naive)
        .earliest()
        .or_else(|| chrono_tz::GapInfo::new(&naive, &tz).and_then(|gap| gap.end))
        .map(|at| at.with_timezone(&Utc))
        .ok_or_else(|| ApiError::BadRequest("Неверный запрос".into()))
}

/// History window in the viewer's calendar dates: `from` is a date in the
/// viewer's zone, default is 30 days before the viewer's today. The returned
/// instant is the inclusive lower bound, so the date in `?from=` is the date
/// printed in the cards.
fn window_from(
    tz: Tz,
    now: DateTime<Utc>,
    from: Option<NaiveDate>,
) -> Result<DateTime<Utc>, ApiError> {
    let today = local(tz, now).date();
    let date = match from {
        None => today - TimeDelta::days(30),
        Some(date) => near_date(today, date)?,
    };
    day_start(tz, date)
}

/// Окно уроков: `from` — дата в поясе зрителя; по умолчанию 30 дней назад
/// от сегодняшнего дня зрителя. Далёкие даты отсекает `near_date`.
fn window(config: &Config, tz: Tz, from: Option<NaiveDate>) -> Result<DateTime<Utc>, ApiError> {
    window_from(tz, config.now().with_timezone(&Utc), from)
}

/// Привязанные активные дети родителя, по имени.
pub async fn children(caller: ParentCaller) -> Result<Json<Children>, ApiError> {
    let children = caller.db.children_of_parent(caller.parent.id).await?;
    Ok(Json(Children {
        children: children
            .iter()
            .map(|s| ChildDto { id: s.id, name: s.name.clone() })
            .collect(),
    }))
}

/// Занятия ребёнка с отметками посещаемости; групповые уроки тоже.
pub async fn lessons(
    caller: ParentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiQuery(query): ApiQuery<FromQuery>,
) -> Result<Json<ParentLessons>, ApiError> {
    let student = child(&caller, id).await?;
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Parent(caller.parent.id),
    )
    .await?;
    let from = window(&caller.config, viewer.tz, query.from)?;
    let lessons = caller.db.student_lessons_from(student.id, from).await?;
    let lessons =
        LessonDto::load_all_in(viewer.tz, &caller.config, &caller.db, &lessons, Some(&student))
            .await?;
    Ok(Json(ParentLessons { lessons }))
}

/// ДЗ ребёнка: уроки окна, у которых есть задание или его работы.
pub async fn homework(
    caller: ParentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiQuery(query): ApiQuery<FromQuery>,
) -> Result<Json<ParentHomework>, ApiError> {
    let student = child(&caller, id).await?;
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Parent(caller.parent.id),
    )
    .await?;
    let from = window(&caller.config, viewer.tz, query.from)?;
    let lessons = caller.db.student_lessons_from(student.id, from).await?;
    let mut items = Vec::new();
    for lesson in &lessons {
        let homework = caller.db.homework(lesson.id).await?;
        let works = caller.db.student_work_details(lesson.id, student.id).await?;
        if homework.is_empty() && works.is_empty() {
            continue;
        }
        items.push(HomeworkItem {
            lesson: LessonDto::load_in(
                viewer.tz,
                &caller.config,
                &caller.db,
                lesson,
                Some(&student),
            )
            .await?,
            homework: homework.iter().map(|m| FileItem::new("homework", m)).collect(),
            works: works.iter().map(WorkItem::from).collect(),
        });
    }
    Ok(Json(ParentHomework { items }))
}

/// Тесты ребёнка: все назначения, новые сверху, с итогом и комментарием проверки.
pub async fn tests(
    caller: ParentCaller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<ParentTests>, ApiError> {
    let student = child(&caller, id).await?;
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Parent(caller.parent.id),
    )
    .await?;
    let infos = caller.db.assignments_for_student(student.id).await?;
    Ok(Json(ParentTests {
        tests: infos
            .iter()
            .map(|info| AssignmentDto::new_in(viewer.tz, info))
            .collect(),
    }))
}

/// Лента заметок репетитора о ребёнке, новые сверху.
pub async fn comments(
    caller: ParentCaller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<ChildComments>, ApiError> {
    let student = child(&caller, id).await?;
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Parent(caller.parent.id),
    )
    .await?;
    let comments = caller.db.student_comments(student.id).await?;
    Ok(Json(ChildComments {
        comments: comments
            .iter()
            .map(|c| CommentDto::new_in(viewer.tz, c))
            .collect(),
    }))
}

/// Баннер оплат ребёнка: та же форма, что у ученика (`GET /api/my/payments`).
/// `child()` до чтения: сервис баннер права не проверяет (item 11).
pub async fn payments(
    caller: ParentCaller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<PaymentsBanner>, ApiError> {
    let student = child(&caller, id).await?;
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Parent(caller.parent.id),
    )
    .await?;
    let banner = service::payments::banner(&caller.db, student.id).await?;
    Ok(Json(PaymentsBanner::load_in(viewer.tz, &caller.db, banner).await?))
}

#[cfg(test)]
mod tests {
    use crate::{
        db::{Booking, PaymentPatch, UtcInterval},
        models::{Attendance, MaterialKind, Who},
        service::now_utc,
        web::{
            auth::{NO_AUTH, PARENT_ONLY, PARENT_READ_ONLY, STRANGER},
            dto::local,
            routes::auth::BAD_CREDENTIALS,
            testing::{self, TUTOR_ID, book, iso, parent, second_tutor, student, tomorrow, upload_body},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, TimeDelta, Utc};
    use serde_json::{Value, json};

    fn err(text: &str) -> Value {
        json!({"error": text})
    }

    async fn get(app: &testing::TestApp, uri: &str, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, uri, user, None).await
    }

    #[tokio::test]
    async fn parent_login_password_and_tma() {
        let app = testing::app("parent-login").await;
        let state = &app.state;
        let ivan = student(&state.db, 42, "Иван").await;
        let web = state
            .db
            .create_web_parent("Ольга", "+7 999 123-45-67")
            .await
            .unwrap()
            .unwrap();
        state.db.link_child(web.parent.id, ivan.id).await.unwrap();

        // Вход по паролю: телефон нормализуется, сессия — в cookie.
        let login = json!({"login": "8 (999) 123-45-67", "password": web.password.clone()});
        let (status, headers, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            "/api/auth/password",
            None,
            Some("application/json"),
            login.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let cookie =
            headers["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();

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
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["role"], "parent");
        assert_eq!(body["name"], "Ольга");

        let children = json!({"children": [{"id": ivan.id, "name": "Иван"}]});
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/parent/children",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), children);

        // Вход по tma: отрицательный id подписывается как любой.
        assert_eq!(
            get(&app, "/api/parent/children", Some(web.parent.user_id)).await,
            (StatusCode::OK, children)
        );

        // Неверный пароль.
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            "/api/auth/password",
            None,
            Some("application/json"),
            json!({"login": "89991234567", "password": "wrong"}).to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err(BAD_CREDENTIALS)
        );

        // Неактивный родитель — посторонний на обоих входах.
        state.db.deactivate_parent(web.parent.user_id).await.unwrap();
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            "/api/auth/password",
            None,
            Some("application/json"),
            login.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(STRANGER));
        assert_eq!(
            get(&app, "/api/parent/children", Some(web.parent.user_id)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
    }

    #[tokio::test]
    async fn children_list_and_child_refusals() {
        let app = testing::app("parent-children").await;
        let state = &app.state;
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let masha = student(&state.db, 44, "Маша").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.link_child(olga.id, masha.id).await.unwrap();

        let (status, body) = get(&app, "/api/parent/children", Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"children": [
                {"id": ivan.id, "name": "Иван"},
                {"id": masha.id, "name": "Маша"},
            ]})
        );

        // Неактивный ребёнок выпадает из списка.
        state.db.deactivate_student(44).await.unwrap();
        let (_, body) = get(&app, "/api/parent/children", Some(55)).await;
        assert_eq!(body, json!({"children": [{"id": ivan.id, "name": "Иван"}]}));

        // Непривязанный, неактивный и несуществующий — одинаковый 404 на всех адресах.
        for id in [petr.id, masha.id, 999] {
            for suffix in ["lessons", "homework", "tests", "comments"] {
                let uri = format!("/api/parent/children/{id}/{suffix}");
                assert_eq!(
                    get(&app, &uri, Some(55)).await,
                    (StatusCode::NOT_FOUND, err("Ученик не найден")),
                    "{uri}"
                );
            }
        }

        // Роли и подпись: проверка роли раньше разбора пути.
        for uri in [
            "/api/parent/children".to_string(),
            format!("/api/parent/children/{}/lessons", ivan.id),
        ] {
            assert_eq!(
                get(&app, &uri, Some(TUTOR_ID)).await,
                (StatusCode::FORBIDDEN, err(PARENT_ONLY)),
                "{uri}"
            );
            assert_eq!(
                get(&app, &uri, Some(42)).await,
                (StatusCode::FORBIDDEN, err(PARENT_ONLY)),
                "{uri}"
            );
            assert_eq!(
                get(&app, &uri, Some(777)).await,
                (StatusCode::FORBIDDEN, err(STRANGER)),
                "{uri}"
            );
            assert_eq!(
                get(&app, &uri, None).await,
                (StatusCode::UNAUTHORIZED, err(NO_AUTH)),
                "{uri}"
            );
        }

        // Битый путь от родителя.
        assert_eq!(
            get(&app, "/api/parent/children/abc/lessons", Some(55)).await,
            (StatusCode::BAD_REQUEST, err("Неверный запрос"))
        );

        state.db.deactivate_parent(55).await.unwrap();
        assert_eq!(
            get(&app, "/api/parent/children", Some(55)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
    }

    #[tokio::test]
    async fn lessons_window_and_attendance() {
        let app = testing::app("parent-lessons").await;
        let (state, config) = (&app.state, &app.state.config);
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();

        let now = chrono::Utc::now();
        let d = TimeDelta::days;
        let past = |days: i64| {
            UtcInterval::new(now - d(days), now - d(days) + TimeDelta::hours(1))
        };
        let Booking::Added(lessons) =
            state.db.add_lessons(Who::Student(ivan.id), &[past(40)]).await.unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let old = lessons[0].id;
        let Booking::Added(lessons) =
            state.db.add_lessons(Who::Student(ivan.id), &[past(10)]).await.unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let recent = lessons[0].id;
        let future = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let group_lesson = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let cancelled = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        state.db.cancel_lesson(cancelled).await.unwrap();
        state.db.set_attendance(recent, Some(Attendance::Absent)).await.unwrap();

        // Окно по умолчанию: 30 дней; отменённый урок неактивен и не виден.
        let uri = format!("/api/parent/children/{}/lessons", ivan.id);
        let ids = |body: &Value| -> Vec<i64> {
            body["lessons"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["id"].as_i64().unwrap())
                .collect()
        };
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&body), [recent, future, group_lesson]);
        assert_eq!(body["lessons"][0]["attendance"], "absent");
        assert!(body["lessons"][1]["attendance"].is_null());
        assert_eq!(body["lessons"][1]["student_id"], ivan.id);
        assert_eq!(body["lessons"][1]["works"], 0);
        assert_eq!(body["lessons"][1]["tests"], 0);
        assert_eq!(body["lessons"][2]["group_id"], group.id);

        // Явный from расширяет окно до старых уроков.
        let today = config.now().date_naive();
        let from = (today - d(45)).to_string();
        let (status, body) = get(&app, &format!("{uri}?from={from}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&body), [old, recent, future, group_lesson]);

        // Битая и далёкие даты.
        let bad = (StatusCode::BAD_REQUEST, err("Неверный запрос"));
        assert_eq!(get(&app, &format!("{uri}?from=bad"), Some(55)).await, bad);
        assert_eq!(
            get(&app, &format!("{uri}?from={}", today + d(3661)), Some(55)).await,
            bad
        );
        assert_eq!(
            get(&app, &format!("{uri}?from={}", today - d(3661)), Some(55)).await,
            bad
        );
    }

    #[tokio::test]
    async fn homework_items_only_own_works() {
        let app = testing::app("parent-homework").await;
        let (state, config) = (&app.state, &app.state.config);
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let p = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let g = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let _e = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        let m = book(state, Who::Student(ivan.id), tomorrow(config, 16)).await;
        let now = now_utc(config);
        state
            .db
            .add_homework(g, MaterialKind::Text, None, Some("Задача 1"), now)
            .await
            .unwrap();
        state
            .db
            .add_work(g, ivan.id, MaterialKind::Text, None, Some("Решение Ивана"), now)
            .await
            .unwrap();
        state
            .db
            .add_work(g, petr.id, MaterialKind::Text, None, Some("Решение Петра"), now)
            .await
            .unwrap();
        let iwid = state
            .db
            .works(g)
            .await
            .unwrap()
            .iter()
            .find(|w| w.student_name == "Иван")
            .unwrap()
            .id;
        state.db.set_work_comment(iwid, Some("Молодец")).await.unwrap();
        state
            .db
            .add_work(p, ivan.id, MaterialKind::Text, None, Some("Решение"), now)
            .await
            .unwrap();
        state
            .db
            .add_material(m, MaterialKind::Text, None, None, Some("Читать гл. 1"), now)
            .await
            .unwrap();

        // Срок ДЗ виден во встроенном уроке; сдача — только своего ребёнка.
        let hw_due = tomorrow(config, 18).and_utc();
        state.db.set_homework_due(p, Some(hw_due)).await.unwrap();
        state.db.set_homework_due(g, Some(hw_due)).await.unwrap();

        // Только уроки с заданием или работами ребёнка; работы — только его.
        let uri = format!("/api/parent/children/{}/homework", ivan.id);
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["lesson"]["id"], p);
        assert_eq!(items[0]["lesson"]["homework_due"], iso(tomorrow(config, 18)));
        assert_eq!(items[0]["lesson"]["homework_submitted"], false);
        assert_eq!(items[0]["homework"], json!([]));
        let works = items[0]["works"].as_array().unwrap();
        assert_eq!(works.len(), 1);
        assert_eq!(works[0]["text"], "Решение");
        assert!(works[0]["comment"].is_null());
        assert_eq!(items[1]["lesson"]["id"], g);
        assert_eq!(items[1]["lesson"]["homework_due"], iso(tomorrow(config, 18)));
        assert_eq!(items[1]["lesson"]["homework_submitted"], false);
        let homework = items[1]["homework"].as_array().unwrap();
        assert_eq!(homework.len(), 1);
        assert_eq!(homework[0]["kind"], "text");
        assert_eq!(homework[0]["text"], "Задача 1");
        assert!(homework[0]["url"].is_null());
        let works = items[1]["works"].as_array().unwrap();
        assert_eq!(works.len(), 1);
        assert_eq!(works[0]["student_name"], "Иван");
        assert_eq!(works[0]["text"], "Решение Ивана");
        assert_eq!(works[0]["comment"], "Молодец");

        // «Готово» Ивана поднимает флаг только у урока g; у p сдачи нет.
        state.db.mark_submitted(g, ivan.id, now_utc(config)).await.unwrap();
        let (_, body) = get(&app, &uri, Some(55)).await;
        let items = body["items"].as_array().unwrap();
        assert_eq!(items[0]["lesson"]["homework_submitted"], false);
        assert_eq!(items[1]["lesson"]["homework_submitted"], true);

        // Старый урок с ДЗ вне окна: по умолчанию не виден, с from — первый.
        let now = chrono::Utc::now();
        let old_interval =
            UtcInterval::new(now - TimeDelta::days(40), now - TimeDelta::days(40) + TimeDelta::hours(1));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[old_interval])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let old = lessons[0].id;
        state
            .db
            .add_homework(old, MaterialKind::Text, None, Some("Старая задача"), now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(body["items"].as_array().unwrap().len(), 2);
        let from = (config.now().date_naive() - TimeDelta::days(45)).to_string();
        let (status, body) = get(&app, &format!("{uri}?from={from}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["lesson"]["id"], old);
        assert!(items[0]["lesson"]["homework_due"].is_null());
    }

    #[tokio::test]
    async fn tests_and_comments_feed() {
        let app = testing::app("parent-tests-comments").await;
        let (state, config) = (&app.state, &app.state.config);
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        let masha = student(&state.db, 44, "Маша").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.link_child(olga.id, masha.id).await.unwrap();

        let survey = json!({"pages":[{"name":"p","elements":[
            {"type":"radiogroup","name":"q1","title":"Столица?","isRequired":true,
             "choices":[{"value":"a","text":"Париж"},{"value":"b","text":"Лондон"}]}]}]});
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            "/api/tests",
            Some(TUTOR_ID),
            Some(json!({"title": "Контрольная", "json": survey, "answers": {"q1": "a"}})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let aid = body["assignment_ids"][0].as_i64().unwrap();

        let uri = format!("/api/parent/children/{}/tests", ivan.id);
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let tests = body["tests"].as_array().unwrap();
        assert_eq!(tests.len(), 1);
        assert_eq!(tests[0]["id"], aid);
        assert_eq!(tests[0]["status"], "assigned");
        assert!(tests[0]["comment"].is_null());
        assert!(tests[0]["grade"].is_null());
        assert_eq!(tests[0]["student_name"], "Иван");
        assert!(tests[0]["auto_score"].is_null());

        // Сдача и проверка: итог и комментарий видны родителю.
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/assignments/{aid}/submit"),
            Some(42),
            Some(json!({"answers": {"q1": "a"}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/assignments/{aid}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5", "comment": "Отлично"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(body["tests"][0]["status"], "reviewed");
        assert_eq!(body["tests"][0]["grade"], "5");
        assert_eq!(body["tests"][0]["comment"], "Отлично");
        assert_eq!(body["tests"][0]["auto_score"], 1);
        assert_eq!(body["tests"][0]["auto_total"], 1);

        // Лента заметок: новые сверху, время в местном поясе репетитора.
        state.db.add_student_comment(ivan.id, "Первая", now_utc(config)).await.unwrap();
        state.db.add_student_comment(ivan.id, "Вторая", now_utc(config)).await.unwrap();
        let (status, body) =
            get(&app, &format!("/api/parent/children/{}/comments", ivan.id), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let comments = body["comments"].as_array().unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0]["text"], "Вторая");
        assert_eq!(comments[1]["text"], "Первая");
        for c in comments {
            NaiveDateTime::parse_from_str(
                c["created_at"].as_str().unwrap(),
                "%Y-%m-%dT%H:%M:%S",
            )
            .unwrap();
        }

        // Ребёнок без назначений и заметок: пустые обёртки.
        assert_eq!(
            get(&app, &format!("/api/parent/children/{}/tests", masha.id), Some(55)).await,
            (StatusCode::OK, json!({"tests": []}))
        );
        assert_eq!(
            get(&app, &format!("/api/parent/children/{}/comments", masha.id), Some(55)).await,
            (StatusCode::OK, json!({"comments": []}))
        );
    }

    #[tokio::test]
    async fn parent_payments_banner() {
        let app = testing::app("parent-payments").await;
        let (state, config) = (&app.state, &app.state.config);
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let l = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let uri = format!("/api/parent/children/{}/payments", ivan.id);
        let empty_details = json!({"phone": null, "qr_url": null});

        // Долгов нет: счёта нет, реквизиты пусты, чек не отправлен.
        assert_eq!(
            get(&app, &uri, Some(55)).await,
            (
                StatusCode::OK,
                json!({"payment": null, "details": empty_details, "receipt_sent": false})
            )
        );

        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p1 = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let p2 = state
            .db
            .add_payment(ivan.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        // Баннер — последний неоплаченный; форма точь-в-точь как у ученика.
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"payment": {
                "id": p2.id, "student_id": ivan.id, "series_id": null,
                "lesson_id": null,
                "lessons": 1, "amount": 1500, "due": "2026-12-15",
                "paid": false, "paid_at": null,
                "created_at": iso(config.local(p2.created_at)),
                "remaining": 1, "receipt_count": 0,
            }, "details": {"phone": null, "qr_url": null}, "receipt_sent": false})
        );
        let (_, mine) = testing::call(
            &app.router,
            Method::GET,
            "/api/my/payments",
            Some(42),
            None,
        )
        .await;
        assert_eq!(body, mine);

        // Первая запись родителя: чек на счёт ребёнка виден в баннере.
        let (content_type, bytes) = upload_body("чек.png", "image/png", b"parent-receipt", None);
        let (status, _, _) = testing::call_raw(
            &app.router,
            Method::POST,
            &format!("/api/payments/{}/receipts", p2.id),
            Some(55),
            Some(&content_type),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let (_, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(body["receipt_sent"], true);
        assert_eq!(body["payment"]["receipt_count"], 1);

        // Реквизиты репетитора отдаются как есть.
        state.db.set_payment_phone(Some("+7 999 123-45-67")).await.unwrap();
        state.db.set_payment_qr("rand", "qr.png", "image/png", 10).await.unwrap();
        let (_, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(
            body["details"],
            json!({"phone": "+7 999 123-45-67", "qr_url": "/api/payment-settings/qr"})
        );

        // Оплата последнего возвращает баннеру предыдущий долг; все оплачены — пусто.
        state
            .db
            .update_payment(
                p2.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                now_utc(config),
            )
            .await
            .unwrap();
        let (_, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(body["payment"]["id"], p1.id);
        assert_eq!(body["receipt_sent"], false);
        state
            .db
            .update_payment(
                p1.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                now_utc(config),
            )
            .await
            .unwrap();
        let (_, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(body["payment"], Value::Null);
        assert_eq!(body["receipt_sent"], false);

        // Роли и битый путь.
        for user in [Some(TUTOR_ID), Some(42)] {
            assert_eq!(
                get(&app, &uri, user).await,
                (StatusCode::FORBIDDEN, err(PARENT_ONLY))
            );
        }
        assert_eq!(
            get(&app, &uri, Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(&app, &uri, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            get(&app, "/api/parent/children/abc/payments", Some(55)).await,
            (StatusCode::BAD_REQUEST, err("Неверный запрос"))
        );

        // PARENT_READ_ONLY у прочих родительских записей не тронут.
        for suffix in ["homework/send", "materials/send"] {
            assert_eq!(
                testing::call(
                    &app.router,
                    Method::POST,
                    &format!("/api/lessons/{l}/{suffix}"),
                    Some(55),
                    None,
                )
                .await,
                (StatusCode::FORBIDDEN, err(PARENT_READ_ONLY))
            );
        }

        // Чужой и несуществующий ребёнок.
        for id in [maria.id, 999] {
            assert_eq!(
                get(&app, &format!("/api/parent/children/{id}/payments"), Some(55)).await,
                (StatusCode::NOT_FOUND, err("Ученик не найден"))
            );
        }

        // Связь ребёнка перепроверяется, неактивный ребёнок выпадает.
        state.db.unlink_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(
            get(&app, &uri, Some(55)).await,
            (StatusCode::NOT_FOUND, err("Ученик не найден"))
        );
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.deactivate_student(42).await.unwrap();
        assert_eq!(
            get(&app, &uri, Some(55)).await,
            (StatusCode::NOT_FOUND, err("Ученик не найден"))
        );
    }

    #[tokio::test]
    async fn parent_a_cannot_read_b_child() {
        let app = testing::app("parent-two-tutors-child").await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);
        let ivan = student(&a, 42, "Иван").await;
        let olga = parent(&a, 55, "Ольга").await;
        a.link_child(olga.id, ivan.id).await.unwrap();
        let boy = student(&b, 77, "Чужой").await;
        let vera = parent(&b, 66, "Вера").await;
        b.link_child(vera.id, boy.id).await.unwrap();

        let (_, body) = get(&app, "/api/parent/children", Some(55)).await;
        assert_eq!(body, json!({"children": [{"id": ivan.id, "name": "Иван"}]}));
        let (_, body) = get(&app, "/api/parent/children", Some(66)).await;
        assert_eq!(body, json!({"children": [{"id": boy.id, "name": "Чужой"}]}));

        // Чужой ребёнок неотличим от несуществующего на всех адресах.
        for suffix in ["lessons", "homework", "tests", "comments"] {
            let foreign = format!("/api/parent/children/{}/{}", boy.id, suffix);
            let missing = format!("/api/parent/children/999999/{}", suffix);
            assert_eq!(
                get(&app, &foreign, Some(55)).await,
                (StatusCode::NOT_FOUND, err("Ученик не найден")),
                "{foreign}"
            );
            assert_eq!(
                get(&app, &foreign, Some(55)).await,
                get(&app, &missing, Some(55)).await,
                "{foreign}"
            );
        }
        assert_eq!(
            get(&app, &format!("/api/parent/children/{}/lessons", boy.id), Some(66)).await.0,
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn parent_a_cannot_read_b_payment() {
        let app = testing::app("parent-two-tutors-payment").await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);
        let ivan = student(&a, 42, "Иван").await;
        let olga = parent(&a, 55, "Ольга").await;
        a.link_child(olga.id, ivan.id).await.unwrap();
        let boy = student(&b, 77, "Чужой").await;
        let vera = parent(&b, 66, "Вера").await;
        b.link_child(vera.id, boy.id).await.unwrap();
        let config_b = app.state.configs.get(&b).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let payment = b
            .add_payment(boy.id, None, None, 1, 500, due, now_utc(&config_b))
            .await
            .unwrap();

        // Связь ребёнка — граница платежа: чужой ребёнок отсекается до баннера.
        let foreign = format!("/api/parent/children/{}/payments", boy.id);
        let missing = "/api/parent/children/999999/payments";
        assert_eq!(
            get(&app, &foreign, Some(55)).await,
            (StatusCode::NOT_FOUND, err("Ученик не найден"))
        );
        assert_eq!(
            get(&app, &foreign, Some(55)).await,
            get(&app, missing, Some(55)).await
        );
        let (status, body) = get(&app, &foreign, Some(66)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["payment"]["id"], payment.id);
    }

    #[test]
    fn window_bounds_use_viewer_zone() {
        use super::window_from;
        let now = "2026-11-03T17:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let vlad = chrono_tz::Asia::Vladivostok;
        // 17:00Z on 3 Nov is already 4 Nov in Vladivostok.
        let today = NaiveDate::from_ymd_opt(2026, 11, 4).unwrap();

        // Default: local midnight of the viewer's today minus 30 days.
        assert_eq!(
            window_from(vlad, now, None).unwrap(),
            "2026-10-04T14:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );
        // Explicit date: local midnight of the viewer's today.
        assert_eq!(
            window_from(vlad, now, Some(today)).unwrap(),
            "2026-11-03T14:00:00Z".parse::<DateTime<Utc>>().unwrap()
        );

        // Validation runs against the viewer's date: 3660 days ahead of 4 Nov is
        // within bounds there, but 3661 days from UTC's 3 Nov, so it is rejected.
        let edge = today + TimeDelta::days(3660);
        assert!(window_from(vlad, now, Some(edge)).is_ok());
        assert!(window_from(chrono_tz::UTC, now, Some(edge)).is_err());
        let far = today + TimeDelta::days(3661);
        assert!(window_from(vlad, now, Some(far)).is_err());
        assert!(window_from(chrono_tz::UTC, now, Some(far)).is_err());
    }

    #[test]
    fn window_from_resolves_skipped_midnight() {
        use super::window_from;
        let tz = chrono_tz::America::Santiago;
        let date = NaiveDate::from_ymd_opt(2026, 9, 6).unwrap();
        let midnight = date.and_hms_opt(0, 0, 0).unwrap();
        // Chile springs forward at local midnight: 00:00 does not exist. The offset
        // before the gap is -04, so the first valid instant is 01:00 at -03 = 04:00Z.
        assert!(tz.from_local_datetime(&midnight).earliest().is_none());
        let now = "2026-09-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let start = window_from(tz, now, Some(date)).unwrap();
        assert_eq!(start, "2026-09-06T04:00:00Z".parse::<DateTime<Utc>>().unwrap());
        assert_eq!(iso(local(tz, start)), "2026-09-06T01:00:00");
    }

    #[tokio::test]
    async fn parent_window_from_is_viewer_local_midnight() {
        let app = testing::app("parent-midnight").await;
        let state = &app.state;
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.set_user_timezone(55, "Asia/Vladivostok").await.unwrap();
        let tz = chrono_tz::Asia::Vladivostok;
        let today = local(tz, chrono::Utc::now()).date();
        let day = today - TimeDelta::days(5);
        let local_midnight = day.and_hms_opt(0, 0, 0).unwrap();
        let midnight = tz
            .from_local_datetime(&local_midnight)
            .unwrap()
            .with_timezone(&Utc);
        // One lesson starts a second before local midnight, one exactly at it.
        let Booking::Added(lessons) = state
            .db
            .add_lessons(
                Who::Student(ivan.id),
                &[
                    UtcInterval::new(
                        midnight - TimeDelta::minutes(30),
                        midnight - TimeDelta::seconds(1),
                    ),
                    UtcInterval::new(midnight, midnight + TimeDelta::minutes(30)),
                ],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let at_midnight = lessons[1].id;

        // The inclusive viewer-local boundary includes the midnight lesson.
        let uri = format!("/api/parent/children/{}/lessons", ivan.id);
        let (status, body) = get(&app, &format!("{uri}?from={day}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<i64> = body["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [at_midnight]);
        assert_eq!(body["lessons"][0]["start"], iso(local_midnight));
        assert_eq!(&body["lessons"][0]["start"].as_str().unwrap()[..10], &day.to_string());

        let next = (day + TimeDelta::days(1)).to_string();
        let (_, body) = get(&app, &format!("{uri}?from={next}"), Some(55)).await;
        assert_eq!(body["lessons"], json!([]));
    }

    #[tokio::test]
    async fn parent_window_default_is_thirty_viewer_days() {
        let app = testing::app("parent-default-window").await;
        let state = &app.state;
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.set_user_timezone(55, "Asia/Vladivostok").await.unwrap();
        let tz = chrono_tz::Asia::Vladivostok;
        let today = local(tz, chrono::Utc::now()).date();
        let day = today - TimeDelta::days(30);
        let midnight = tz
            .from_local_datetime(&day.and_hms_opt(0, 0, 0).unwrap())
            .unwrap()
            .with_timezone(&Utc);
        // Local today - 31 23:59, i.e. just before the default boundary.
        let before = UtcInterval::new(
            midnight - TimeDelta::seconds(60),
            midnight - TimeDelta::seconds(30),
        );
        let at_boundary = UtcInterval::new(midnight, midnight + TimeDelta::minutes(30));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[before, at_boundary])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let at_midnight = lessons[1].id;

        let uri = format!("/api/parent/children/{}/lessons", ivan.id);
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let ids: Vec<i64> = body["lessons"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["id"].as_i64().unwrap())
            .collect();
        assert_eq!(ids, [at_midnight]);
    }

    #[tokio::test]
    async fn parent_homework_and_payments_use_viewer_zone() {
        let app = testing::app("parent-viewer-times").await;
        let (state, config) = (&app.state, &app.state.config);
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.set_user_timezone(55, "Asia/Yekaterinburg").await.unwrap();
        let tz = chrono_tz::Asia::Yekaterinburg;
        let start = tomorrow(config, 19);
        let id = book(state, Who::Student(ivan.id), start).await;
        let due = start.and_utc();
        state
            .db
            .add_homework(id, MaterialKind::Text, None, Some("Задача"), now_utc(config))
            .await
            .unwrap();
        state.db.set_homework_due(id, Some(due)).await.unwrap();

        // 19:00Z is the next local day at +5.
        let uri = format!("/api/parent/children/{}/homework", ivan.id);
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        let card = &items[0]["lesson"];
        assert_eq!(card["start"], iso(local(tz, start.and_utc())));
        assert_eq!(card["homework_due"], iso(local(tz, due)));
        assert_ne!(card["start"], iso(config.local(start.and_utc())));
        assert_ne!(card["homework_due"], iso(config.local(due)));

        let fixed_at = "2026-11-03T17:00:00Z".parse::<DateTime<Utc>>().unwrap();
        state
            .db
            .add_payment(
                ivan.id,
                None,
                None,
                4,
                6000,
                NaiveDate::from_ymd_opt(2026, 12, 15).unwrap(),
                fixed_at,
            )
            .await
            .unwrap();
        let uri = format!("/api/parent/children/{}/payments", ivan.id);
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        // 17:00Z + 5 is 22:00 the same local day.
        assert_eq!(body["payment"]["created_at"], "2026-11-03T22:00:00");
        assert_eq!(body["payment"]["due"], "2026-12-15");
    }

    #[tokio::test]
    async fn parent_tests_and_comments_use_viewer_zone() {
        let app = testing::app("parent-viewer-tests").await;
        let (state, config) = (&app.state, &app.state.config);
        let olga = parent(&state.db, 55, "Ольга").await;
        let ivan = student(&state.db, 42, "Иван").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.set_user_timezone(55, "Asia/Yekaterinburg").await.unwrap();
        let tz = chrono_tz::Asia::Yekaterinburg;
        let lesson = book(state, Who::Student(ivan.id), tomorrow(config, 19)).await;

        let survey = json!({"pages":[{"name":"p","elements":[
            {"type":"radiogroup","name":"q1","title":"Столица?","isRequired":true,
             "choices":[{"value":"a","text":"Париж"},{"value":"b","text":"Лондон"}]}]}]});
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            "/api/tests",
            Some(TUTOR_ID),
            Some(json!({"title": "Контрольная", "json": survey, "answers": {"q1": "a"}})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}, "lesson_id": lesson})),
        )
        .await;
        let aid = body["assignment_ids"][0].as_i64().unwrap();
        testing::call(
            &app.router,
            Method::POST,
            &format!("/api/assignments/{aid}/submit"),
            Some(42),
            Some(json!({"answers": {"q1": "a"}})),
        )
        .await;
        testing::call(
            &app.router,
            Method::POST,
            &format!("/api/assignments/{aid}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5"})),
        )
        .await;

        // 19:00Z is the next local day at +5.
        let info = state.db.assignments_for_student(ivan.id).await.unwrap().remove(0);
        let uri = format!("/api/parent/children/{}/tests", ivan.id);
        let (status, body) = get(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let card = &body["tests"][0];
        assert_eq!(card["lesson_start"], iso(local(tz, info.lesson_start.unwrap())));
        assert_eq!(card["created_at"], iso(local(tz, info.created_at)));
        assert_eq!(card["submitted_at"], iso(local(tz, info.submitted_at.unwrap())));
        assert_eq!(card["status"], "reviewed");
        assert_ne!(card["lesson_start"], iso(config.local(info.lesson_start.unwrap())));

        // Fixed comment time: 17:00Z is 22:00 for the parent, 17:00 for the tutor.
        let at = DateTime::parse_from_rfc3339("2026-11-03T17:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        state.db.add_student_comment(ivan.id, "Первая", at).await.unwrap();
        let (status, body) =
            get(&app, &format!("/api/parent/children/{}/comments", ivan.id), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["comments"][0]["created_at"], "2026-11-03T22:00:00");
        let (_, body) =
            get(&app, &format!("/api/students/{}/comments", ivan.id), Some(TUTOR_ID)).await;
        assert_eq!(body["comments"][0]["created_at"], "2026-11-03T17:00:00");
    }
}
