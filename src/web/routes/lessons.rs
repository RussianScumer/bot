//! Репетитор: неделя, карточка урока, перенос, отмена, материалы и ДЗ.
use crate::{
    bot::role::Role,
    db::ViewerId,
    models::{Attendance, Student},
    schedule::{Move, week_start},
    service::{self, Refusal},
    text,
    web::{
        AppState,
        auth::{self, Caller, Tutor},
        dto::{LessonDto, ViewerTz},
        error::ApiError,
        extract::{ApiJson, ApiPath, ApiQuery, near_date},
    },
};
use axum::{Json, extract::State, http::StatusCode};
use chrono::{NaiveDate, NaiveDateTime};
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

pub async fn start_materials(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::lessons::start_materials(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn start_homework(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::homework::start_homework(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct BoardBody {
    text: String,
}

/// Задание на доске: описание обязательно. Ученики получают уведомление сразу,
/// а черновик репетитора не заканчивается — он может принадлежать другому экрану.
pub async fn add_board_homework(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<BoardBody>,
) -> Result<StatusCode, ApiError> {
    service::homework::add_board_homework(&tutor.config, &tutor.db, id, &body.text).await??;
    service::homework::assign_notice(&state.bot, &tutor.config, &tutor.db, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Удаляет задание неотменённого урока вместе с файлами на диске; прошедший урок разрешён.
pub async fn clear_homework(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::homework::clear_homework(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn week(
    tutor: Tutor,
    ApiQuery(query): ApiQuery<WeekQuery>,
) -> Result<Json<Week>, ApiError> {
    let today = tutor.config.now().date_naive();
    let monday = week_start(near_date(today, query.start.unwrap_or(today))?);
    let lessons = service::week_lessons(&tutor.config, &tutor.db, monday).await?;
    let lessons = LessonDto::load_all(&tutor.config, &tutor.db, &lessons, None).await?;
    Ok(Json(Week {
        monday,
        today,
        lessons,
    }))
}

/// Карточка урока: репетитору любая, родителю — уроки его детей
/// (счётчики работ и тестов — по его детям), ученику по-прежнему закрыта.
pub async fn lesson(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Card>, ApiError> {
    // Ученику отказываем до поиска урока, как раньше отказывал экстрактор Tutor.
    if matches!(caller.role, Role::Student(_)) {
        return Err(ApiError::Forbidden(auth::TUTOR_ONLY));
    }
    let Some(lesson) = caller.db.lesson(id).await? else {
        return Err(Refusal::NotFound("Урок не найден").into());
    };
    let members = match lesson.group_id {
        Some(group_id) => service::member_names(&caller.db, group_id).await?,
        None => Vec::new(),
    };
    let dto = match &caller.role {
        Role::Tutor => LessonDto::load(&caller.config, &caller.db, &lesson, None).await?,
        Role::Parent(parent) => {
            let recipients = caller.db.lesson_recipients(id).await?;
            let children: Vec<Student> = caller
                .db
                .children_of_parent(parent.id)
                .await?
                .into_iter()
                .filter(|c| recipients.contains(&c.user_id))
                .collect();
            if children.is_empty() {
                return Err(Refusal::NotFound("Урок не найден").into());
            }
            let viewer = ViewerTz::load(
                &caller.db,
                caller.config.behavior().timezone,
                ViewerId::Parent(parent.id),
            )
            .await?;
            let materials = caller.db.material_count(id).await?;
            let homework = caller.db.homework_count(id).await?;
            let mut works = 0;
            let mut tests = 0;
            // Родителю флаг общий: ДЗ сдано, когда сдали все его дети в уроке.
            let mut homework_submitted = true;
            for child in &children {
                works += caller.db.student_work_count(id, child.id).await?;
                tests += caller.db.student_lesson_test_count(id, child.id).await?;
                homework_submitted &= caller.db.submission(id, child.id).await?.is_some();
            }
            let payment_status =
                service::payments::lesson_status(&caller.config, &caller.db, &lesson).await?;
            LessonDto::new_in(
                viewer.tz,
                &caller.config,
                &lesson,
                materials,
                homework,
                works,
                tests,
                payment_status,
                homework_submitted,
            )
        }
        Role::Student(_) => unreachable!("отказ ученику выше"),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    Ok(Json(Card { lesson: dto, members }))
}

#[derive(Deserialize)]
pub struct MoveCheckBody {
    start: NaiveDateTime,
    #[serde(default)]
    whole_series: bool,
}

#[derive(Deserialize)]
pub struct MoveBody {
    start: NaiveDateTime,
    #[serde(default)]
    whole_series: bool,
    #[serde(default)]
    skip_taken: bool,
}

#[derive(Deserialize)]
pub struct DurationBody {
    minutes: u64,
    #[serde(default)]
    whole_series: bool,
}

#[derive(Deserialize)]
pub struct CancelBody {
    #[serde(default)]
    whole_series: bool,
}

#[derive(Deserialize)]
pub struct SwapBody {
    start: NaiveDateTime,
}

#[derive(Serialize)]
pub struct SwapWith {
    lesson_id: i64,
    title: String,
    from: NaiveDateTime,
    to: NaiveDateTime,
}

#[derive(Serialize)]
pub struct SwapChecked {
    title: String,
    /// Две ноги обмена: выбранный урок первым.
    moves: Vec<MoveDto>,
    /// Урок, чьё время занимают.
    with: SwapWith,
    /// id уроков, которые обмен выведет из серии (пусто, если оба разовые).
    /// Список, а не флаг: приложение должно назвать ученика, у которого серия рвётся,
    /// а у урока B оно других полей не просит.
    leaves_series: Vec<i64>,
    summary: String,
}

#[derive(Serialize)]
pub struct Swapped {
    lesson_ids: Vec<i64>,
    summary: String,
    delivered: bool,
}

/// Строка подтверждения: те же части и в том же порядке, что собирает `swapping::commit`
/// в `Swap::summary`; тест `swap_moves_both_lessons` пинит их равенство.
fn swap_summary(pair: &service::swapping::Pair) -> String {
    let [a, b] = &pair.moves;
    format!(
        "{}: {}; {}: {}",
        pair.lesson.title,
        text::lesson_move(a.from.start, a.to.start),
        pair.other.title,
        text::lesson_move(b.from.start, b.to.start),
    )
}

#[derive(Serialize)]
pub struct MoveDto {
    lesson_id: i64,
    from: NaiveDateTime,
    to: NaiveDateTime,
}

impl From<&Move> for MoveDto {
    fn from(m: &Move) -> Self {
        MoveDto {
            lesson_id: m.lesson_id,
            from: m.from.start,
            to: m.to.start,
        }
    }
}

fn moves(list: &[Move]) -> Vec<MoveDto> {
    list.iter().map(MoveDto::from).collect()
}

#[derive(Serialize)]
pub struct MoveChecked {
    title: String,
    whole_series: bool,
    moves: Vec<MoveDto>,
    free: Vec<MoveDto>,
    taken: Vec<MoveDto>,
    summary: String,
}

#[derive(Serialize)]
pub struct Moved {
    lesson_ids: Vec<i64>,
    summary: String,
    delivered: bool,
}

#[derive(Serialize)]
pub struct DurationChanged {
    lesson_ids: Vec<i64>,
    summary: String,
    delivered: bool,
}

#[derive(Serialize)]
pub struct CancelledDto {
    cancelled: Vec<NaiveDateTime>,
    summary: String,
    delivered: bool,
}

pub async fn move_check(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<MoveCheckBody>,
) -> Result<Json<MoveChecked>, ApiError> {
    let today = tutor.config.now().date_naive();
    near_date(today, body.start.date())?;
    let prepared =
        service::moving::prepare(&tutor.config, &tutor.db, id, body.whole_series, body.start)
            .await??;
    Ok(Json(MoveChecked {
        title: prepared.target.lesson.title.clone(),
        whole_series: prepared.target.whole_series,
        moves: moves(&prepared.moves),
        free: moves(&prepared.check.free),
        taken: moves(&prepared.check.taken),
        summary: prepared.summary(),
    }))
}

pub async fn move_lesson(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<MoveBody>,
) -> Result<Json<Moved>, ApiError> {
    let today = tutor.config.now().date_naive();
    near_date(today, body.start.date())?;
    let moved = service::moving::commit(
        &state.bot,
        &tutor.config,
        &tutor.db,
        id,
        body.whole_series,
        body.start,
        body.skip_taken,
    )
    .await??;
    Ok(Json(Moved {
        lesson_ids: moved.check.free.iter().map(|m| m.lesson_id).collect(),
        summary: moved.summary,
        delivered: moved.delivered,
    }))
}

/// Правка длительности: меняется только конец урока или всей будущей серии.
/// Проверки и отказ — в сервисе; здесь только тело запроса и ответ.
pub async fn set_duration(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<DurationBody>,
) -> Result<Json<DurationChanged>, ApiError> {
    let changed = service::duration::commit(
        &state.bot,
        &tutor.config,
        &tutor.db,
        id,
        body.whole_series,
        body.minutes,
    )
    .await??;
    Ok(Json(DurationChanged {
        lesson_ids: changed.lesson_ids,
        summary: changed.summary,
        delivered: changed.delivered,
    }))
}

pub async fn swap_check(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<SwapBody>,
) -> Result<Json<SwapChecked>, ApiError> {
    let today = tutor.config.now().date_naive();
    near_date(today, body.start.date())?;
    let pair = service::swapping::prepare(&tutor.config, &tutor.db, id, body.start).await??;
    Ok(Json(SwapChecked {
        title: pair.lesson.title.clone(),
        moves: moves(&pair.moves),
        with: SwapWith {
            lesson_id: pair.other.id,
            title: pair.other.title.clone(),
            from: pair.moves[1].from.start,
            to: pair.moves[1].to.start,
        },
        leaves_series: pair
            .moves
            .iter()
            .zip([&pair.lesson, &pair.other])
            .filter(|(_, leg)| leg.series_id.is_some())
            .map(|(m, _)| m.lesson_id)
            .collect(),
        summary: swap_summary(&pair),
    }))
}

pub async fn swap(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<SwapBody>,
) -> Result<Json<Swapped>, ApiError> {
    let today = tutor.config.now().date_naive();
    near_date(today, body.start.date())?;
    let swap =
        service::swapping::commit(&state.bot, &tutor.config, &tutor.db, id, body.start).await??;
    Ok(Json(Swapped {
        lesson_ids: swap.pair.moves.iter().map(|m| m.lesson_id).collect(),
        summary: swap.summary,
        delivered: swap.delivered,
    }))
}

pub async fn cancel(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<CancelBody>,
) -> Result<Json<CancelledDto>, ApiError> {
    let c = service::lessons::cancel(&state.bot, &tutor.config, &tutor.db, id, body.whole_series)
        .await??;
    Ok(Json(CancelledDto {
        cancelled: c.starts,
        summary: c.summary,
        delivered: c.delivered,
    }))
}

#[derive(Deserialize)]
pub struct AttendanceBody {
    #[serde(default)]
    attendance: Option<Attendance>,
}

/// Отметка репетитора о посещении: ставит, меняет или снимает у прошедшего активного урока.
pub async fn set_attendance(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<AttendanceBody>,
) -> Result<StatusCode, ApiError> {
    service::lessons::set_attendance(&state.bot, &tutor.config, &tutor.db, id, body.attendance)
        .await??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct DueBody {
    #[serde(deserialize_with = "due_value")]
    due: Option<NaiveDateTime>,
}

/// Поле `due` обязательно: пропуск — битый запрос, а не «убрать срок» (с `deserialize_with`
/// serde не подставляет `None` за отсутствующее поле). `null` — убрать срок; строка —
/// местное время `ГГГГ-ММ-ДДTЧЧ:ММ[:СС]`: webapp шлёт минуты без секунд, а chrono
/// при разборе требует секунды, поэтому минуты читаем отдельным форматом.
fn due_value<'de, D>(de: D) -> Result<Option<NaiveDateTime>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let Some(s) = Option::<String>::deserialize(de)? else {
        return Ok(None);
    };
    s.parse::<NaiveDateTime>()
        .or_else(|_| NaiveDateTime::parse_from_str(&s, "%Y-%m-%dT%H:%M"))
        .map(Some)
        .map_err(serde::de::Error::custom)
}

/// Срок сдачи ДЗ: местное время репетитора (`ГГГГ-ММ-ДДTЧЧ:ММ`) или `null` — убрать срок.
/// Проверки и отказ — в сервисе; здесь только тело запроса и ответ.
pub async fn set_homework_due(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<DueBody>,
) -> Result<StatusCode, ApiError> {
    service::homework::set_due(&tutor.config, &tutor.db, id, body.due).await??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
pub struct HomeworkStatusBody {
    status: service::homework::HomeworkStatus,
}

/// Кто сдал ДЗ урока: срок, счётчики и список активных получателей.
/// Отменённый урок статус тоже показывает; прошедший — тем более.
pub async fn homework_status(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<HomeworkStatusBody>, ApiError> {
    let Some(status) = service::homework::status(&tutor.config, &tutor.db, id).await? else {
        return Err(Refusal::NotFound("Урок не найден").into());
    };
    Ok(Json(HomeworkStatusBody { status }))
}

#[derive(Serialize)]
pub struct HomeworkOverview {
    items: Vec<service::homework::HomeworkOverviewItem>,
}

/// Обзор ДЗ репетитора: неотменённые уроки с заданием по сроку, без срока — в конце.
pub async fn homework_overview(tutor: Tutor) -> Result<Json<HomeworkOverview>, ApiError> {
    let items = service::homework::overview(&tutor.config, &tutor.db).await?;
    Ok(Json(HomeworkOverview { items }))
}

#[cfg(test)]
mod tests {
    use crate::{
        db::{Booking, PaymentPatch, UtcInterval},
        models::{Attendance, DraftKind, MaterialKind, Who},
        schedule::week_start,
        service::now_utc,
        web::{
            auth::{NO_AUTH, STRANGER, TUTOR_ONLY},
            dto::local,
            testing::{
                self, CHANGED, TUTOR_ID, book, book_for, iso, lesson_ids, parent, student,
                tomorrow,
            },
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
                "board_url": null,
                "attendance": null,
                "materials": 0,
                "homework": 0,
                "homework_due": null,
                "homework_submitted": false,
                "works": 0,
                "tests": 0,
                "payment_status": "no_invoices",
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
                "board_url": null,
                "attendance": null,
                "materials": 0,
                "homework": 0,
                "homework_due": null,
                "homework_submitted": false,
                "works": 0,
                "tests": 0,
                "payment_status": "no_invoices",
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

    #[tokio::test]
    async fn parent_lesson_card_uses_viewer_zone() {
        let app = testing::app("lessons-parent-viewer-zone").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.set_user_timezone(55, "Asia/Yekaterinburg").await.unwrap();
        let tz = chrono_tz::Asia::Yekaterinburg;
        // 19:00Z is 00:00 the next day in Yekaterinburg.
        let start = tomorrow(config, 19);
        let id = book(state, Who::Student(ivan.id), start).await;
        let lesson = state.db.lesson(id).await.unwrap().unwrap();
        let router = &app.router;
        let get = |user| async move {
            testing::call(router, Method::GET, &format!("/api/lessons/{id}"), user, None).await
        };

        let (status, body) = get(Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["start"], iso(local(tz, lesson.starts_at)));
        assert_eq!(body["lesson"]["end"], iso(local(tz, lesson.ends_at)));

        // The tutor card keeps the tutor-zone strings.
        let (_, tutor) = get(Some(TUTOR_ID)).await;
        assert_eq!(tutor["lesson"]["start"], iso(config.local(lesson.starts_at)));
        assert_eq!(tutor["lesson"]["end"], iso(config.local(lesson.ends_at)));
        assert_ne!(body["lesson"]["start"], tutor["lesson"]["start"]);
    }

    #[tokio::test]
    async fn parent_lesson_card() {
        let app = testing::app("lessons-parent-card").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();

        // Прошедший урок с отметкой о посещении.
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
        let past_id = lessons[0].id;
        state.db.set_attendance(past_id, Some(Attendance::Absent)).await.unwrap();

        let g = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let f = book(state, Who::Student(petr.id), tomorrow(config, 14)).await;
        let c = book(state, Who::Student(ivan.id), tomorrow(config, 16)).await;
        state.db.cancel_lesson(c).await.unwrap();

        // Оплаченный счёт Ивана: родитель видит статус оплаты в карточках.
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let inv = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now)
            .await
            .unwrap();
        state
            .db
            .update_payment(
                inv.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                now,
            )
            .await
            .unwrap();

        // Работы в групповом уроке: одна Ивана, две Петра.
        state
            .db
            .add_work(g, ivan.id, MaterialKind::Text, None, Some("Решение Ивана"), now_utc(config))
            .await
            .unwrap();
        for _ in 0..2 {
            state
                .db
                .add_work(g, petr.id, MaterialKind::Text, None, Some("Решение Петра"), now_utc(config))
                .await
                .unwrap();
        }
        // Тест урока: назначения обоим участникам группы.
        let survey = json!({"pages":[{"name":"p","elements":[
            {"type":"radiogroup","name":"q1","title":"Столица?","isRequired":true,
             "choices":[{"value":"a","text":"Париж"},{"value":"b","text":"Лондон"}]}]}]});
        let (status, body) = post(
            &app,
            "/api/tests",
            json!({"title": "Контрольная", "json": survey, "answers": {"q1": "a"}}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        let (status, body) = post(
            &app,
            &format!("/api/tests/{tid}/assign"),
            json!({"who": {"kind": "group", "id": group.id}, "lesson_id": g}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["assignment_ids"].as_array().unwrap().len(), 2);

        let router = &app.router;
        let get = |uri: String, id| async move {
            testing::call(router, Method::GET, &uri, id, None).await
        };

        // Прошедший урок своего ребёнка: отметка и блокировка видны; журнала нет —
        // badge показывает «не оплачено».
        let (status, body) = get(format!("/api/lessons/{past_id}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["attendance"], "absent");
        assert_eq!(body["lesson"]["locked"], "Урок уже прошёл");
        assert_eq!(body["lesson"]["payment_status"], "unpaid");
        assert_eq!(body["members"], json!([]));

        // Счётчики работ и тестов — сумма по детям-получателям, не по всему уроку.
        let (status, body) = get(format!("/api/lessons/{g}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["works"], 1);
        assert_eq!(body["lesson"]["tests"], 1);
        // Группа смешанная: Иван оплатил, у Петра счёта нет.
        assert_eq!(body["lesson"]["payment_status"], "unpaid");
        assert_eq!(body["members"], json!(["Иван", "Пётр"]));
        let (_, body) = get(format!("/api/lessons/{g}"), Some(TUTOR_ID)).await;
        assert_eq!(body["lesson"]["works"], 3);
        assert_eq!(body["lesson"]["tests"], 2);

        // Срок ДЗ и сдача: родителю флаг общий по его детям, репетитору — false.
        let hw_due = tomorrow(config, 18).and_utc();
        state.db.set_homework_due(g, Some(hw_due)).await.unwrap();
        let (_, body) = get(format!("/api/lessons/{g}"), Some(55)).await;
        assert_eq!(body["lesson"]["homework_due"], iso(tomorrow(config, 18)));
        assert_eq!(body["lesson"]["homework_submitted"], false);
        state.db.mark_submitted(g, ivan.id, now_utc(config)).await.unwrap();
        let (_, body) = get(format!("/api/lessons/{g}"), Some(55)).await;
        assert_eq!(body["lesson"]["homework_submitted"], true);
        let (_, body) = get(format!("/api/lessons/{g}"), Some(TUTOR_ID)).await;
        assert_eq!(body["lesson"]["homework_submitted"], false);

        // Второй ребёнок в группе: счётчики растут до уроковых.
        state.db.link_child(olga.id, petr.id).await.unwrap();
        let (_, body) = get(format!("/api/lessons/{g}"), Some(55)).await;
        assert_eq!(body["lesson"]["works"], 3);
        assert_eq!(body["lesson"]["tests"], 2);
        // Пётр не сдал: общий флаг снова false; сдача Петра поднимает его.
        assert_eq!(body["lesson"]["homework_submitted"], false);
        state.db.mark_submitted(g, petr.id, now_utc(config)).await.unwrap();
        let (_, body) = get(format!("/api/lessons/{g}"), Some(55)).await;
        assert_eq!(body["lesson"]["homework_submitted"], true);
        state.db.unlink_child(olga.id, petr.id).await.unwrap();
        assert_eq!(
            get(format!("/api/lessons/{f}"), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            get(format!("/api/lessons/{}", g + 1000), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );

        // Отменённый урок своего ребёнка виден со статусом cancelled.
        let (status, body) = get(format!("/api/lessons/{c}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["status"], "cancelled");
        assert_eq!(body["lesson"]["locked"], "Урок отменён");
        assert_eq!(body["lesson"]["payment_status"], "paid");

        // Роли: ученику по-прежнему отказ до поиска урока.
        assert_eq!(
            get(format!("/api/lessons/{past_id}"), Some(42)).await,
            (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
        );
        assert_eq!(
            get(format!("/api/lessons/{past_id}"), Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(format!("/api/lessons/{past_id}"), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            get("/api/lessons/abc".into(), Some(55)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn two_tutors_lesson_card_is_404() {
        let app = testing::app("lessons-two-tutors").await;
        let other = testing::second_tutor(&app).await;
        let b = app.state.db.scoped(other);
        let boy = student(&b, 77, "Чужой").await;
        let lesson = book_for(
            &app,
            other,
            Who::Student(boy.id),
            tomorrow(&app.state.config, 10),
        )
        .await;
        let day = tomorrow(&app.state.config, 10).date();
        let router = &app.router;
        let get = |uri: String, id| async move {
            testing::call(router, Method::GET, &uri, id, None).await
        };

        let (status, body) = get(format!("/api/week?start={day}"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!ids(&body).contains(&lesson));

        let foreign = get(format!("/api/lessons/{lesson}"), Some(TUTOR_ID)).await;
        assert_eq!(foreign, (StatusCode::NOT_FOUND, err("Урок не найден")));
        assert_eq!(
            foreign,
            get("/api/lessons/999999".into(), Some(TUTOR_ID)).await
        );

        let (status, body) = get(format!("/api/lessons/{lesson}"), Some(other)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["id"], lesson);
    }

    async fn post(app: &testing::TestApp, uri: &str, body: Value) -> (StatusCode, Value) {
        testing::call(&app.router, Method::POST, uri, Some(TUTOR_ID), Some(body)).await
    }

    async fn put(app: &testing::TestApp, uri: &str, body: Value) -> (StatusCode, Value) {
        testing::call(&app.router, Method::PUT, uri, Some(TUTOR_ID), Some(body)).await
    }

    async fn get_lesson(app: &testing::TestApp, id: i64) -> Value {
        testing::call(
            &app.router,
            Method::GET,
            &format!("/api/lessons/{id}"),
            Some(TUTOR_ID),
            None,
        )
        .await
        .1["lesson"]
            .clone()
    }

    fn mv(id: i64, from: chrono::NaiveDateTime, to: chrono::NaiveDateTime) -> Value {
        json!({"lesson_id": id, "from": iso(from), "to": iso(to)})
    }

    fn err(text: &str) -> Value {
        json!({"error": text})
    }

    #[tokio::test]
    async fn move_single() {
        let app = testing::app("lessons-move-single").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let (t10, t11, t12) = (
            tomorrow(config, 10),
            tomorrow(config, 11),
            tomorrow(config, 12),
        );
        let own = book(state, Who::Student(ivan.id), t10).await;
        book(state, Who::Student(petr.id), t12).await;
        let check = format!("/api/lessons/{own}/move/check");
        let go = format!("/api/lessons/{own}/move");

        let (status, body) = post(&app, &check, json!({"start": iso(t11)})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["title"], "Иван");
        assert_eq!(body["whole_series"], false);
        assert_eq!(body["moves"], json!([mv(own, t10, t11)]));
        assert_eq!(body["free"], body["moves"]);
        assert_eq!(body["taken"], json!([]));
        assert!(!body["summary"].as_str().unwrap().is_empty());

        let (_, body) = post(
            &app,
            &check,
            json!({"start": iso(t11), "whole_series": true}),
        )
        .await;
        assert_eq!(body["whole_series"], false);

        let (_, body) = post(&app, &check, json!({"start": iso(t12)})).await;
        assert_eq!(body["taken"], json!([mv(own, t10, t12)]));
        assert_eq!(body["free"], json!([]));

        let (status, body) = post(&app, &go, json!({"start": iso(t12)})).await;
        assert_eq!((status, body), (StatusCode::CONFLICT, err(CHANGED)));

        let (status, body) = post(&app, &go, json!({"start": iso(t11)})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_ids"], json!([own]));
        assert!(!body["summary"].as_str().unwrap().is_empty());
        assert_eq!(body["delivered"], false);
        assert_eq!(get_lesson(&app, own).await["start"], iso(t11));

        let (status, body) = post(&app, &go, json!({"start": iso(t11)})).await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, err("Урок уже в это время"))
        );

        let past = tomorrow(config, 10) - TimeDelta::days(2);
        let (status, body) = post(&app, &go, json!({"start": iso(past)})).await;
        assert_eq!(
            (status, body),
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Это время уже прошло")
            )
        );

        let missing = format!("/api/lessons/{}/move", own + 1000);
        let (status, body) = post(&app, &missing, json!({"start": iso(t11)})).await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );

        let gone = book(state, Who::Student(ivan.id), tomorrow(config, 15)).await;
        state.db.cancel_lesson(gone).await.unwrap();
        let (status, body) = post(
            &app,
            &format!("/api/lessons/{gone}/move"),
            json!({"start": iso(t11)}),
        )
        .await;
        assert_eq!((status, body), (StatusCode::CONFLICT, err("Урок отменён")));
    }

    #[tokio::test]
    async fn move_series() {
        let app = testing::app("lessons-move-series").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let week = TimeDelta::days(7);
        let (t14, t15) = (tomorrow(config, 14), tomorrow(config, 15));
        let (status, created) = post(
            &app,
            "/api/bookings",
            json!({"who": {"kind": "student", "id": ivan.id}, "start": iso(t14), "weeks": 3}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids = lesson_ids(&created);
        let [a, b, c] = ids[..] else {
            panic!("{ids:?}")
        };
        book(state, Who::Student(petr.id), t15 + week).await;

        let body = json!({"start": iso(t15), "whole_series": true});
        let (status, checked) =
            post(&app, &format!("/api/lessons/{a}/move/check"), body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(checked["whole_series"], true);
        assert_eq!(
            checked["moves"],
            json!([
                mv(a, t14, t15),
                mv(b, t14 + week, t15 + week),
                mv(c, t14 + week * 2, t15 + week * 2)
            ])
        );
        assert_eq!(checked["taken"], json!([mv(b, t14 + week, t15 + week)]));
        assert_eq!(
            checked["free"],
            json!([mv(a, t14, t15), mv(c, t14 + week * 2, t15 + week * 2)])
        );

        let go = format!("/api/lessons/{a}/move");
        let (status, body_err) = post(&app, &go, body.clone()).await;
        assert_eq!((status, body_err), (StatusCode::CONFLICT, err(CHANGED)));
        let mut skipping = body;
        skipping["skip_taken"] = json!(true);
        let (status, moved) = post(&app, &go, skipping).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(moved["lesson_ids"], json!([a, c]));
        assert_eq!(moved["delivered"], false);
    }

    #[tokio::test]
    async fn duration_single() {
        let app = testing::app("lessons-duration-single").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let t10 = tomorrow(config, 10);
        let id = book(state, Who::Student(ivan.id), t10).await;
        state.db.mark_reminded(id, 1440).await.unwrap();
        state.db.mark_reminded(id, 30).await.unwrap();
        let uri = format!("/api/lessons/{id}/duration");

        // Уже такая длительность — отказ, ничего не записано.
        assert_eq!(
            put(&app, &uri, json!({"minutes": 60})).await,
            (StatusCode::CONFLICT, err("Урок уже такой длительности"))
        );

        let (status, body) = put(&app, &uri, json!({"minutes": 90})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_ids"], json!([id]));
        assert_eq!(
            body["summary"],
            format!("{}–11:30, было до 11:00", crate::text::moment(t10))
        );
        // Положительный Telegram id и недоступный бот: сообщение не дошло.
        assert_eq!(body["delivered"], false);

        let card = get_lesson(&app, id).await;
        assert_eq!(card["start"], iso(t10));
        assert_eq!(card["end"], iso(t10 + TimeDelta::minutes(90)));
        assert_eq!(card["series_id"], Value::Null);
        // Напоминания привязаны к началу и не забыты (окно (from, to] по началу).
        let start = t10.and_utc();
        let upcoming = state
            .db
            .upcoming_lessons(start - TimeDelta::days(1), start)
            .await
            .unwrap();
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].sent_min, Some(30));

        // Двойное нажатие: commit перечитывает урок — отказ «уже такой длительности».
        assert_eq!(
            put(&app, &uri, json!({"minutes": 90})).await,
            (StatusCode::CONFLICT, err("Урок уже такой длительности"))
        );
        // Другая длительность — новая правка поверх изменённого урока.
        let (status, body) = put(&app, &uri, json!({"minutes": 120})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_ids"], json!([id]));
        assert_eq!(
            get_lesson(&app, id).await["end"],
            iso(t10 + TimeDelta::minutes(120))
        );
    }

    #[tokio::test]
    async fn duration_series() {
        let app = testing::app("lessons-duration-series").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let week = TimeDelta::days(7);
        let t10 = tomorrow(config, 10);
        let (status, created) = post(
            &app,
            "/api/bookings",
            json!({"who": {"kind": "student", "id": ivan.id}, "start": iso(t10), "weeks": 3}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids = lesson_ids(&created);
        let [a, b, c] = ids[..] else {
            panic!("{ids:?}")
        };
        state.db.mark_reminded(a, 30).await.unwrap();

        let (status, body) = put(
            &app,
            &format!("/api/lessons/{a}/duration"),
            json!({"minutes": 90, "whole_series": true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_ids"], json!([a, b, c]));
        assert_eq!(body["summary"], "3 урока, теперь по 90 мин");
        assert_eq!(body["delivered"], false);
        for (i, id) in ids.iter().enumerate() {
            let card = get_lesson(&app, *id).await;
            let start = t10 + week * i as i32;
            assert_eq!(card["start"], iso(start));
            assert_eq!(card["end"], iso(start + TimeDelta::minutes(90)));
            // Серия сохраняется: правка длительности не выводит урок из серии.
            assert_eq!(card["series_id"], a);
        }
        let start = t10.and_utc();
        let upcoming = state
            .db
            .upcoming_lessons(start - TimeDelta::days(1), start)
            .await
            .unwrap();
        assert_eq!(upcoming[0].sent_min, Some(30));

        // Правка одного урока серии: меняется только его конец, series_id остаётся.
        let (status, body) = put(
            &app,
            &format!("/api/lessons/{b}/duration"),
            json!({"minutes": 120}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_ids"], json!([b]));
        let card = get_lesson(&app, b).await;
        assert_eq!(card["end"], iso(t10 + week + TimeDelta::minutes(120)));
        assert_eq!(card["series_id"], a);
        assert_eq!(
            get_lesson(&app, c).await["end"],
            iso(t10 + week * 2 + TimeDelta::minutes(90))
        );

        // whole_series у разового урока игнорируется: правится только он.
        let petr = student(&state.db, 43, "Пётр").await;
        let solo = book(state, Who::Student(petr.id), tomorrow(config, 14)).await;
        let (status, body) = put(
            &app,
            &format!("/api/lessons/{solo}/duration"),
            json!({"minutes": 90, "whole_series": true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_ids"], json!([solo]));
    }

    #[tokio::test]
    async fn duration_refusals() {
        let app = testing::app("lessons-duration-refusals").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let t10 = tomorrow(config, 10);
        let ivan_id = book(state, Who::Student(ivan.id), t10).await;
        let maria_id = book(state, Who::Student(maria.id), tomorrow(config, 11)).await;

        // Сосед вплотную к старому концу: удлинение занято, ничего не записано.
        assert_eq!(
            put(&app, &format!("/api/lessons/{ivan_id}/duration"), json!({"minutes": 90})).await,
            (StatusCode::CONFLICT, err("Это время занято другим уроком"))
        );
        assert_eq!(get_lesson(&app, ivan_id).await["end"], iso(tomorrow(config, 11)));
        assert_eq!(get_lesson(&app, maria_id).await["end"], iso(tomorrow(config, 12)));

        // Несуществующий и отменённый уроки.
        assert_eq!(
            put(
                &app,
                &format!("/api/lessons/{}/duration", ivan_id + 1000),
                json!({"minutes": 90}),
            )
            .await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        let gone = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        state.db.cancel_lesson(gone).await.unwrap();
        assert_eq!(
            put(&app, &format!("/api/lessons/{gone}/duration"), json!({"minutes": 90})).await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );

        // Прошедший и идущий урок уже заперты: locked() смотрит на начало.
        let now = chrono::Utc::now();
        for span in [
            UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1)),
            UtcInterval::new(now - TimeDelta::minutes(30), now + TimeDelta::minutes(30)),
        ] {
            let Booking::Added(lessons) = state
                .db
                .add_lessons(Who::Student(ivan.id), &[span])
                .await
                .unwrap()
            else {
                panic!("свободное время должно записаться");
            };
            assert_eq!(
                put(
                    &app,
                    &format!("/api/lessons/{}/duration", lessons[0].id),
                    json!({"minutes": 90}),
                )
                .await,
                (StatusCode::CONFLICT, err("Урок уже прошёл"))
            );
        }
    }

    #[tokio::test]
    async fn duration_bad_body_and_roles() {
        let app = testing::app("lessons-duration-bad").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        parent(&state.db, 55, "Ольга").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let uri = format!("/api/lessons/{id}/duration");
        let valid = json!({"minutes": 90});
        let call = |uri: String, user: Option<i64>, body: Option<Value>| {
            let router = app.router.clone();
            async move { testing::call(&router, Method::PUT, &uri, user, body).await }
        };

        // Роли: экстрактор Tutor отказывает до разбора тела и пути.
        assert_eq!(
            call(uri.clone(), None, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        for user in [42, 55, 777] {
            assert_eq!(
                call(uri.clone(), Some(user), Some(valid.clone())).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{user}"
            );
        }
        assert_eq!(
            call(uri.clone(), Some(TUTOR_ID), None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            call("/api/lessons/abc/duration".into(), Some(TUTOR_ID), Some(valid.clone())).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        for body in [
            json!({}),
            json!({"minutes": "90"}),
            json!({"minutes": -5}),
            json!({"minutes": 1.5}),
            json!({"minutes": null}),
            json!({"minutes": 90, "whole_series": "yes"}),
        ] {
            assert_eq!(
                call(uri.clone(), Some(TUTOR_ID), Some(body.clone())).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{body}"
            );
        }
        // Ноль и переполнение: serde пропускает, сервис отказывает — 422.
        for body in [json!({"minutes": 0}), json!({"minutes": u64::MAX})] {
            assert_eq!(
                call(uri.clone(), Some(TUTOR_ID), Some(body.clone())).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(crate::service::BAD_MINUTES)),
                "{body}"
            );
        }
        // Урок не тронут.
        assert_eq!(get_lesson(&app, id).await["end"], iso(tomorrow(config, 11)));
    }

    #[tokio::test]
    async fn swap_moves_both_lessons() {
        let app = testing::app("lessons-swap").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let (t10, t12) = (tomorrow(config, 10), tomorrow(config, 12));
        let ivan_lesson = book(state, Who::Student(ivan.id), t10).await;
        let petr_lesson = book(state, Who::Student(petr.id), t12).await;

        let check = format!("/api/lessons/{ivan_lesson}/swap/check");
        let go = format!("/api/lessons/{ivan_lesson}/swap");
        let (status, body) = post(&app, &check, json!({"start": iso(t12)})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["title"], "Иван");
        assert_eq!(
            body["moves"],
            json!([mv(ivan_lesson, t10, t12), mv(petr_lesson, t12, t10),])
        );
        assert_eq!(
            body["with"],
            json!({
                "lesson_id": petr_lesson,
                "title": "Пётр",
                "from": iso(t12),
                "to": iso(t10),
            })
        );
        assert_eq!(body["leaves_series"], json!([]));
        assert!(!body["summary"].as_str().unwrap().is_empty());

        let (status, done) = post(&app, &go, json!({"start": iso(t12)})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(done["lesson_ids"], json!([ivan_lesson, petr_lesson]));
        assert_eq!(done["delivered"], false);
        // Пин против расхождения: сводка коммита равна сводке проверки.
        assert_eq!(done["summary"], body["summary"]);

        let a = get_lesson(&app, ivan_lesson).await;
        let b = get_lesson(&app, petr_lesson).await;
        assert_eq!(a["start"], iso(t12));
        assert_eq!(a["end"], iso(tomorrow(config, 13)));
        assert_eq!(b["start"], iso(t10));
        assert_eq!(b["end"], iso(tomorrow(config, 11)));
    }

    #[tokio::test]
    async fn swap_refusals() {
        let app = testing::app("lessons-swap-refusals").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        let (t10, t12, t14, t18, t20) = (
            tomorrow(config, 10),
            tomorrow(config, 12),
            tomorrow(config, 14),
            tomorrow(config, 18),
            tomorrow(config, 20),
        );
        let a = book(state, Who::Student(ivan.id), t10).await;
        book(state, Who::Student(ivan.id), t12).await;
        book(state, Who::Group(group.id), t14).await;
        let gone = book(state, Who::Student(ivan.id), t18).await;
        state.db.cancel_lesson(gone).await.unwrap();
        let b = book(state, Who::Student(petr.id), t20).await;

        let check = format!("/api/lessons/{a}/swap/check");
        let go = format!("/api/lessons/{a}/swap");
        let at = |start: chrono::NaiveDateTime| json!({"start": iso(start)});
        let cases = [
            (
                format!("/api/lessons/{}/swap/check", a + 1000),
                at(t12),
                StatusCode::NOT_FOUND,
                "Урок не найден",
            ),
            (
                check.clone(),
                at(t18),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Это время свободно, меняться не с чем",
            ),
            (
                check.clone(),
                at(t12),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Это уроки одного ученика",
            ),
            (
                check.clone(),
                at(t14),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Групповые уроки в обмене не участвуют",
            ),
            (
                format!("/api/lessons/{gone}/swap/check"),
                json!({"start": iso(t20)}),
                StatusCode::CONFLICT,
                "Урок отменён",
            ),
            (
                check.clone(),
                json!({"start": iso(t10 - TimeDelta::days(2))}),
                StatusCode::UNPROCESSABLE_ENTITY,
                "Это время уже прошло",
            ),
        ];
        for (uri, body, status, text) in cases {
            assert_eq!(post(&app, &uri, body).await, (status, err(text)), "{uri}");
        }

        // Успешный обмен, затем повтор того же запроса: урок уже стоит на выбранном
        // времени — правило 2 срабатывает раньше поиска арендатора.
        let (status, done) = post(&app, &go, json!({"start": iso(t20)})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(done["lesson_ids"], json!([a, b]));
        assert_eq!(
            post(&app, &go, json!({"start": iso(t20)})).await,
            (StatusCode::CONFLICT, err("Урок уже в это время"))
        );

        for (user, status, text) in [
            (Some(42), StatusCode::FORBIDDEN, TUTOR_ONLY),
            (None, StatusCode::UNAUTHORIZED, NO_AUTH),
        ] {
            for uri in [&check, &go] {
                assert_eq!(
                    testing::call(
                        &app.router,
                        Method::POST,
                        uri,
                        user,
                        Some(json!({"start": iso(t12)})),
                    )
                    .await,
                    (status, err(text)),
                    "{uri}"
                );
            }
        }
    }

    #[tokio::test]
    async fn swap_whole_series_lesson_leaves_series() {
        let app = testing::app("lessons-swap-series").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let (t14, t15) = (tomorrow(config, 14), tomorrow(config, 15));
        let (status, created) = post(
            &app,
            "/api/bookings",
            json!({"who": {"kind": "student", "id": ivan.id}, "start": iso(t14), "weeks": 3}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids = lesson_ids(&created);
        let [a, next, _c] = ids[..] else {
            panic!("{ids:?}")
        };
        let solo = book(state, Who::Student(petr.id), t15).await;

        let body = json!({"start": iso(t15)});
        let (status, checked) =
            post(&app, &format!("/api/lessons/{a}/swap/check"), body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        // Из серии выйдет только выбранное срабатывание: разовый урок B не в списке.
        assert_eq!(checked["leaves_series"], json!([a]));

        let (status, _) = post(&app, &format!("/api/lessons/{a}/swap"), body).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(get_lesson(&app, a).await["series_id"], Value::Null);
        assert_eq!(get_lesson(&app, solo).await["series_id"], Value::Null);
        assert_eq!(get_lesson(&app, next).await["series_id"], a);
    }

    #[tokio::test]
    async fn cancel_lesson_and_series() {
        let app = testing::app("lessons-cancel").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let week = TimeDelta::days(7);
        let t16 = tomorrow(config, 16);
        let (_, created) = post(
            &app,
            "/api/bookings",
            json!({"who": {"kind": "student", "id": ivan.id}, "start": iso(t16), "weeks": 3}),
        )
        .await;
        let ids = lesson_ids(&created);
        let [a, b, _c] = ids[..] else {
            panic!("{ids:?}")
        };

        let (status, body) = post(
            &app,
            &format!("/api/lessons/{b}/cancel"),
            json!({"whole_series": true}),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["cancelled"],
            json!([iso(t16 + week), iso(t16 + week * 2)])
        );
        assert!(!body["summary"].as_str().unwrap().is_empty());
        assert_eq!(body["delivered"], false);
        assert_eq!(get_lesson(&app, a).await["status"], "active");

        let one = format!("/api/lessons/{a}/cancel");
        let (status, body) = post(&app, &one, json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["cancelled"], json!([iso(t16)]));
        let (status, body) = post(&app, &one, json!({})).await;
        assert_eq!((status, body), (StatusCode::CONFLICT, err("Урок отменён")));

        let group = state.db.upsert_group("Python").await.unwrap();
        let in_group = book(state, Who::Group(group.id), tomorrow(config, 18)).await;
        let (status, body) =
            post(&app, &format!("/api/lessons/{in_group}/cancel"), json!({})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["delivered"], true);

        let (status, body) = post(
            &app,
            &format!("/api/lessons/{}/cancel", a + 1000),
            json!({}),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
    }

    #[tokio::test]
    async fn mutation_bad_body_and_roles() {
        let app = testing::app("lessons-mutation-bad").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let t = tomorrow(config, 10);
        let id = book(state, Who::Student(ivan.id), t).await;
        let valid = json!({"start": iso(tomorrow(config, 11))});
        let call = |uri: String, user: Option<i64>, body: Option<Value>| {
            let router = app.router.clone();
            async move { testing::call(&router, Method::POST, &uri, user, body).await }
        };
        for action in ["move/check", "move", "cancel"] {
            let uri = format!("/api/lessons/{id}/{action}");
            let (status, body) = call(uri.clone(), None, None).await;
            assert_eq!(
                (status, body),
                (StatusCode::UNAUTHORIZED, err(NO_AUTH)),
                "{action}"
            );
            let (status, body) = call(uri.clone(), Some(42), Some(valid.clone())).await;
            assert_eq!(
                (status, body),
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{action}"
            );
            let (status, body) = call(uri.clone(), Some(TUTOR_ID), None).await;
            assert_eq!(
                (status, body),
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{action}"
            );
            let (status, body) = call(
                format!("/api/lessons/abc/{action}"),
                Some(TUTOR_ID),
                Some(valid.clone()),
            )
            .await;
            assert_eq!(
                (status, body),
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{action}"
            );
            if action != "cancel" {
                for start in [json!("bad"), json!(iso(t + TimeDelta::days(3661)))] {
                    let (status, body) =
                        call(uri.clone(), Some(TUTOR_ID), Some(json!({"start": start}))).await;
                    assert_eq!(
                        (status, body),
                        (StatusCode::BAD_REQUEST, err(BAD)),
                        "{action}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn materials_start() {
        let app = testing::app("lessons-materials-start").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let router = &app.router;
        let start = |id: String, user: Option<i64>| async move {
            testing::call(
                router,
                Method::POST,
                &format!("/api/lessons/{id}/materials/start"),
                user,
                None,
            )
            .await
        };

        assert_eq!(
            start(id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.draft(TUTOR_ID, chrono::Utc::now()).await.unwrap(),
            Some((id, crate::models::DraftKind::Materials))
        );
        assert_eq!(
            start((id + 100).to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            start("abc".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            start(id.to_string(), Some(42)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        assert_eq!(
            start(id.to_string(), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        state.db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            start(id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );
    }

    #[tokio::test]
    async fn homework_start() {
        let app = testing::app("lessons-homework-start").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let router = &app.router;
        let start = |id: String, user: Option<i64>| async move {
            testing::call(
                router,
                Method::POST,
                &format!("/api/lessons/{id}/homework/start"),
                user,
                None,
            )
            .await
        };

        assert_eq!(
            start(id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.draft(TUTOR_ID, chrono::Utc::now()).await.unwrap(),
            Some((id, DraftKind::Homework))
        );
        assert_eq!(
            start((id + 100).to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            start("abc".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            start(id.to_string(), Some(42)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        assert_eq!(
            start(id.to_string(), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );

        // Прошедший урок разрешён: ДЗ делается после урока.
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
        assert_eq!(
            start(lessons[0].id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );

        state.db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            start(id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );
    }

    #[tokio::test]
    async fn board_homework_route() {
        let app = testing::app("lessons-board-homework").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let router = &app.router;
        let add = |id: String, user: Option<i64>, body: Option<Value>| async move {
            testing::call(
                router,
                Method::POST,
                &format!("/api/lessons/{id}/homework/board"),
                user,
                body,
            )
            .await
        };

        // Описание обрезается и сохраняется обычным заданием на доске.
        assert_eq!(
            add(
                id.to_string(),
                Some(TUTOR_ID),
                Some(json!({"text": "  Сделать на доске  "}))
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let board = state.db.homework(id).await.unwrap().pop().unwrap();
        assert_eq!(board.kind, MaterialKind::Board);
        assert_eq!(board.text.as_deref(), Some("Сделать на доске"));

        assert_eq!(
            add(id.to_string(), Some(TUTOR_ID), Some(json!({"text": "   "}))).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Опишите задание: что сделать на доске")
            )
        );
        assert_eq!(
            add(
                (id + 100).to_string(),
                Some(TUTOR_ID),
                Some(json!({"text": "Доска"}))
            )
            .await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            add("abc".into(), Some(TUTOR_ID), Some(json!({"text": "Доска"}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            add(id.to_string(), Some(42), Some(json!({"text": "Доска"}))).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        assert_eq!(
            add(id.to_string(), None, Some(json!({"text": "Доска"}))).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
        state.db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            add(id.to_string(), Some(TUTOR_ID), Some(json!({"text": "Доска"}))).await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );
    }

    #[tokio::test]
    async fn homework_clear() {
        let app = testing::app("lessons-homework-clear").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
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
        let router = &app.router;
        let clear = |id: String, user: Option<i64>| async move {
            testing::call(
                router,
                Method::POST,
                &format!("/api/lessons/{id}/homework/clear"),
                user,
                None,
            )
            .await
        };

        assert_eq!(
            clear(id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(state.db.homework_count(id).await.unwrap(), 0);
        assert_eq!(
            clear((id + 100).to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            clear("abc".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            clear(id.to_string(), Some(42)).await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        assert_eq!(
            clear(id.to_string(), None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );

        // Прошедший урок разрешён: задание можно убрать и после урока.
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
        assert_eq!(
            clear(late.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(state.db.homework_count(late).await.unwrap(), 0);

        state.db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            clear(id.to_string(), Some(TUTOR_ID)).await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );
    }

    #[tokio::test]
    async fn homework_due_set_clear_and_refusals() {
        let app = testing::app("lessons-homework-due").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let uri = format!("/api/lessons/{id}/homework/due");
        let t18 = tomorrow(config, 18);

        // Формат webapp datetime-local: минуты без секунд.
        let minute = t18.format("%Y-%m-%dT%H:%M").to_string();
        assert_eq!(
            put(&app, &uri, json!({"due": minute})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(t18.and_utc())
        );

        // Смена срока и снятие через null.
        assert_eq!(
            put(&app, &uri, json!({"due": iso(tomorrow(config, 20))})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(tomorrow(config, 20).and_utc())
        );
        assert_eq!(
            put(&app, &uri, json!({"due": null})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(state.db.lesson(id).await.unwrap().unwrap().homework_due, None);

        // Прошедший срок — отказ, ничего не записано.
        let past = config.now().naive_local() - TimeDelta::hours(1);
        assert_eq!(
            put(&app, &uri, json!({"due": iso(past)})).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err("Срок уже прошёл"))
        );
        assert_eq!(state.db.lesson(id).await.unwrap().unwrap().homework_due, None);

        // Несуществующий и отменённый уроки; снятие срока у отменённого тоже отказ.
        assert_eq!(
            put(
                &app,
                &format!("/api/lessons/{}/homework/due", id + 1000),
                json!({"due": iso(t18)}),
            )
            .await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        let gone = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        state.db.cancel_lesson(gone).await.unwrap();
        for body in [json!({"due": iso(t18)}), json!({"due": null})] {
            assert_eq!(
                put(&app, &format!("/api/lessons/{gone}/homework/due"), body).await,
                (StatusCode::CONFLICT, err("Урок отменён"))
            );
        }

        // Прошедший урок разрешён: ДЗ делается после урока (блокирует только отмена).
        let now = chrono::Utc::now();
        let span = UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[span])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(
            put(
                &app,
                &format!("/api/lessons/{}/homework/due", lessons[0].id),
                json!({"due": iso(t18)}),
            )
            .await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
    }

    #[tokio::test]
    async fn homework_due_bad_body_and_roles() {
        let app = testing::app("lessons-homework-due-bad").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        parent(&state.db, 55, "Ольга").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let uri = format!("/api/lessons/{id}/homework/due");
        let valid = json!({"due": iso(tomorrow(config, 18))});
        let call = |uri: String, user: Option<i64>, body: Option<Value>| {
            let router = app.router.clone();
            async move { testing::call(&router, Method::PUT, &uri, user, body).await }
        };

        // Роли: экстрактор Tutor отказывает до разбора тела и пути.
        assert_eq!(
            call(uri.clone(), None, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        for user in [42, 55, 777] {
            assert_eq!(
                call(uri.clone(), Some(user), Some(valid.clone())).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{user}"
            );
        }
        assert_eq!(
            call(uri.clone(), Some(TUTOR_ID), None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            call("/api/lessons/abc/homework/due".into(), Some(TUTOR_ID), Some(valid.clone())).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        // Поле due обязательно: {} — битый запрос, а не «убрать срок».
        for body in [
            json!({}),
            json!({"due": "bad"}),
            json!({"due": 5}),
            json!({"due": true}),
            json!({"due": []}),
        ] {
            assert_eq!(
                call(uri.clone(), Some(TUTOR_ID), Some(body.clone())).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{body}"
            );
        }
        // Урок не тронут.
        assert_eq!(state.db.lesson(id).await.unwrap().unwrap().homework_due, None);
    }

    #[tokio::test]
    async fn homework_status_shape_and_roles() {
        let app = testing::app("lessons-homework-status").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        parent(&state.db, 55, "Ольга").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let g = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let uri = format!("/api/lessons/{g}/homework/status");
        let router = &app.router;
        let get = |uri: String, user: Option<i64>| async move {
            testing::call(router, Method::GET, &uri, user, None).await
        };

        // Без срока и без сдач: список по имени, счётчики нулевые.
        let (status, body) = get(uri.clone(), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"status": {
                "due": null,
                "submitted": 0,
                "total": 2,
                "students": [
                    {"student_id": ivan.id, "name": "Иван", "submitted_at": null, "late": false},
                    {"student_id": petr.id, "name": "Пётр", "submitted_at": null, "late": false}
                ]
            }})
        );

        // Сдача после срока: late у Ивана; времена местные, формат как у start.
        let due = now_utc(config) - TimeDelta::hours(1);
        let at = now_utc(config);
        state.db.set_homework_due(g, Some(due)).await.unwrap();
        state.db.mark_submitted(g, ivan.id, at).await.unwrap();
        let (status, body) = get(uri.clone(), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"status": {
                "due": iso(config.local(due)),
                "submitted": 1,
                "total": 2,
                "students": [
                    {"student_id": ivan.id, "name": "Иван", "submitted_at": iso(config.local(at)), "late": true},
                    {"student_id": petr.id, "name": "Пётр", "submitted_at": null, "late": false}
                ]
            }})
        );

        // Снятие срока через PUT: due null, late снова false, сдача остаётся.
        assert_eq!(
            put(&app, &format!("/api/lessons/{g}/homework/due"), json!({"due": null})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let (_, body) = get(uri.clone(), Some(TUTOR_ID)).await;
        assert_eq!(body["status"]["due"], Value::Null);
        assert_eq!(body["status"]["submitted"], 1);
        assert_eq!(body["status"]["students"][0]["late"], false);

        // Несуществующий урок — 404; отменённый урок статус тоже показывает.
        assert_eq!(
            get(format!("/api/lessons/{}/homework/status", g + 1000), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        state.db.cancel_lesson(g).await.unwrap();
        let (status, _) = get(uri.clone(), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);

        // Роли и битый путь.
        for user in [42, 55, 777] {
            assert_eq!(
                get(uri.clone(), Some(user)).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{user}"
            );
        }
        assert_eq!(
            get(uri.clone(), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            get("/api/lessons/abc/homework/status".into(), Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn homework_overview_items_and_roles() {
        let app = testing::app("lessons-homework-overview").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        parent(&state.db, 55, "Ольга").await;
        let router = &app.router;
        let get = |user: Option<i64>| async move {
            testing::call(router, Method::GET, "/api/homework", user, None).await
        };

        // Пустой обзор — пустой список, не 404.
        assert_eq!(get(Some(TUTOR_ID)).await, (StatusCode::OK, json!({"items": []})));

        let a = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let b = book(state, Who::Student(ivan.id), tomorrow(config, 12)).await;
        let c = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        // Урок без задания и отменённый урок с заданием в обзор не попадают.
        book(state, Who::Student(ivan.id), tomorrow(config, 16)).await;
        let e = book(state, Who::Student(ivan.id), tomorrow(config, 18)).await;
        for id in [a, b, c, e] {
            state
                .db
                .add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now_utc(config))
                .await
                .unwrap();
        }
        state.db.cancel_lesson(e).await.unwrap();
        let now = now_utc(config);
        state.db.set_homework_due(a, Some(now + TimeDelta::hours(2))).await.unwrap();
        state.db.set_homework_due(c, Some(now - TimeDelta::hours(2))).await.unwrap();
        state.db.mark_submitted(a, ivan.id, now).await.unwrap();

        // Порядок базы: просроченный, ближайший срок, без срока — в конце.
        let (status, body) = get(Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["items"].as_array().unwrap();
        assert_eq!(
            items.iter().map(|i| i["lesson_id"].as_i64().unwrap()).collect::<Vec<_>>(),
            vec![c, a, b]
        );
        assert_eq!(
            items[1],
            json!({
                "lesson_id": a,
                "title": "Иван",
                "start": iso(tomorrow(config, 10)),
                "due": iso(config.local(now + TimeDelta::hours(2))),
                "submitted": 1,
                "total": 1
            })
        );
        assert_eq!(items[0]["submitted"].as_i64(), Some(0));
        assert_eq!(items[0]["total"].as_i64(), Some(1));
        assert_eq!(items[2]["due"], Value::Null);

        // Роли.
        for user in [42, 55, 777] {
            assert_eq!(
                get(Some(user)).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{user}"
            );
        }
        assert_eq!(
            get(None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
    }

    #[tokio::test]
    async fn attendance_set_change_clear_and_refusals() {
        let app = testing::app("lessons-attendance").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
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
        let id = lessons[0].id;
        let uri = format!("/api/lessons/{id}/attendance");
        let mark = |id: i64, body: Value| {
            let app = &app;
            async move {
                post(app, &format!("/api/lessons/{id}/attendance"), body).await
            }
        };

        assert_eq!(
            post(&app, &uri, json!({"attendance": "attended"})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.lesson(id).await.unwrap().unwrap().attendance,
            Some(Attendance::Attended)
        );
        assert_eq!(
            post(&app, &uri, json!({"attendance": "absent"})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.lesson(id).await.unwrap().unwrap().attendance,
            Some(Attendance::Absent)
        );
        assert_eq!(
            post(&app, &uri, json!({"attendance": null})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(state.db.lesson(id).await.unwrap().unwrap().attendance, None);
        assert_eq!(
            post(&app, &uri, json!({"attendance": "attended"})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        // Отсутствие поля снимает отметку.
        assert_eq!(
            post(&app, &uri, json!({})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(state.db.lesson(id).await.unwrap().unwrap().attendance, None);
        assert_eq!(
            post(&app, &uri, json!({"attendance": "xxx"})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );

        let future = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        assert_eq!(
            mark(future, json!({"attendance": "attended"})).await,
            (StatusCode::CONFLICT, err("Урок ещё не прошёл"))
        );
        let ongoing =
            UtcInterval::new(now - TimeDelta::minutes(30), now + TimeDelta::minutes(30));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[ongoing])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(
            mark(lessons[0].id, json!({"attendance": "attended"})).await,
            (StatusCode::CONFLICT, err("Урок ещё не прошёл"))
        );
        state.db.cancel_lesson(future).await.unwrap();
        assert_eq!(
            mark(future, json!({"attendance": "attended"})).await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );
        assert_eq!(
            mark(id + 1000, json!({"attendance": "attended"})).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(state.db.lesson(future).await.unwrap().unwrap().attendance, None);

        // Групповой прошедший урок тоже отмечается.
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        let group_past = UtcInterval::new(now - TimeDelta::hours(4), now - TimeDelta::hours(3));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Group(group.id), &[group_past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(
            mark(lessons[0].id, json!({"attendance": "absent"})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );

        // Роли и битый путь.
        parent(&state.db, 55, "Ольга").await;
        let valid = json!({"attendance": "attended"});
        for (user, status, text) in [
            (Some(42), StatusCode::FORBIDDEN, TUTOR_ONLY),
            (Some(55), StatusCode::FORBIDDEN, TUTOR_ONLY),
            (None, StatusCode::UNAUTHORIZED, NO_AUTH),
        ] {
            assert_eq!(
                testing::call(&app.router, Method::POST, &uri, user, Some(valid.clone())).await,
                (status, err(text))
            );
        }
        assert_eq!(
            post(&app, "/api/lessons/abc/attendance", valid).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn week_payment_status() {
        let app = testing::app("lessons-week-paid").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let petr = student(&state.db, 44, "Пётр").await;
        // Счета: у Ивана неоплаченный, у Марии оплаченный, у Петра нет.
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let inv_ivan = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let inv_maria = state
            .db
            .add_payment(maria.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        state
            .db
            .update_payment(
                inv_maria.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                now_utc(config),
            )
            .await
            .unwrap();
        let python = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(python.id, ivan.id).await.unwrap();
        state.db.toggle_member(python.id, maria.id).await.unwrap();
        let empty = state.db.upsert_group("Пустая").await.unwrap();
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let maria_lesson = book(state, Who::Student(maria.id), tomorrow(config, 11)).await;
        let petr_lesson = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;
        let in_group = book(state, Who::Group(python.id), tomorrow(config, 13)).await;
        let in_empty = book(state, Who::Group(empty.id), tomorrow(config, 14)).await;

        let day = tomorrow(config, 10).date();
        let router = &app.router;
        let get = |uri: String| async move {
            testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await
        };
        let (status, body) = get(format!("/api/week?start={day}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            ids(&body),
            [own, maria_lesson, petr_lesson, in_group, in_empty]
        );
        let lessons = body["lessons"].as_array().unwrap();
        assert_eq!(lessons[0]["payment_status"], "unpaid");
        assert_eq!(lessons[1]["payment_status"], "paid");
        assert_eq!(lessons[2]["payment_status"], "no_invoices");
        // Группа смешанная: Иван не оплатил, Мария оплатила. В пустой группе счетов нет.
        assert_eq!(lessons[3]["payment_status"], "unpaid");
        assert_eq!(lessons[4]["payment_status"], "no_invoices");

        // Оплата Ивана делает группу полностью оплаченной.
        state
            .db
            .update_payment(
                inv_ivan.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                now_utc(config),
            )
            .await
            .unwrap();
        let (_, body) = get(format!("/api/week?start={day}")).await;
        let lessons = body["lessons"].as_array().unwrap();
        assert_eq!(lessons[0]["payment_status"], "paid");
        assert_eq!(lessons[3]["payment_status"], "paid");
    }

    #[tokio::test]
    async fn lesson_card_payment_status() {
        let app = testing::app("lessons-card-paid").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let own = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let cancelled = book(state, Who::Student(ivan.id), tomorrow(config, 12)).await;
        state.db.cancel_lesson(cancelled).await.unwrap();
        let router = &app.router;
        let get = |id: i64| async move {
            testing::call(
                router,
                Method::GET,
                &format!("/api/lessons/{id}"),
                Some(TUTOR_ID),
                None,
            )
            .await
        };
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();

        // Счетов нет — и у активного, и у отменённого урока.
        let (status, body) = get(own).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["payment_status"], "no_invoices");
        let (_, body) = get(cancelled).await;
        assert_eq!(body["lesson"]["payment_status"], "no_invoices");

        let p1 = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(own).await;
        assert_eq!(body["lesson"]["payment_status"], "unpaid");
        let (_, body) = get(cancelled).await;
        assert_eq!(body["lesson"]["payment_status"], "unpaid");

        state
            .db
            .update_payment(
                p1.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                now_utc(config),
            )
            .await
            .unwrap();
        let (_, body) = get(own).await;
        assert_eq!(body["lesson"]["payment_status"], "paid");

        // Оплаченный пакет с остатком покрывает будущий урок: новый неоплаченный
        // счёт его не отменяет.
        state
            .db
            .add_payment(ivan.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(own).await;
        assert_eq!(body["lesson"]["payment_status"], "paid");
    }

    #[tokio::test]
    async fn lesson_card_group_payment_status() {
        let app = testing::app("lessons-card-group-paid").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let python = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(python.id, ivan.id).await.unwrap();
        state.db.toggle_member(python.id, maria.id).await.unwrap();
        let empty = state.db.upsert_group("Пустая").await.unwrap();
        let g = book(state, Who::Group(python.id), tomorrow(config, 12)).await;
        let e = book(state, Who::Group(empty.id), tomorrow(config, 14)).await;
        let router = &app.router;
        let get = |id: i64| async move {
            testing::call(
                router,
                Method::GET,
                &format!("/api/lessons/{id}"),
                Some(TUTOR_ID),
                None,
            )
            .await
        };
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();

        // Счетов нет ни у кого; пустая группа — тоже «не выставлены счета».
        let (status, body) = get(g).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson"]["payment_status"], "no_invoices");
        let (_, body) = get(e).await;
        assert_eq!(body["lesson"]["payment_status"], "no_invoices");

        // Смесь: у Ивана оплаченный счёт, у Марии счёта нет.
        let p_ivan = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        state
            .db
            .update_payment(
                p_ivan.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                now_utc(config),
            )
            .await
            .unwrap();
        let (_, body) = get(g).await;
        assert_eq!(body["lesson"]["payment_status"], "unpaid");

        // Все активные участники оплатили.
        let p_maria = state
            .db
            .add_payment(maria.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        state
            .db
            .update_payment(
                p_maria.id,
                &PaymentPatch {
                    paid: Some(true),
                    ..Default::default()
                },
                now_utc(config),
            )
            .await
            .unwrap();
        let (_, body) = get(g).await;
        assert_eq!(body["lesson"]["payment_status"], "paid");

        // Новый неоплаченный счёт Марии больше не решает: оплаченный пакет
        // с остатком покрывает будущий урок.
        state
            .db
            .add_payment(maria.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        let (_, body) = get(g).await;
        assert_eq!(body["lesson"]["payment_status"], "paid");

        // Неактивная участница не считается: остался только оплаченный Иван.
        state.db.deactivate_student(maria.user_id).await.unwrap();
        let (_, body) = get(g).await;
        assert_eq!(body["lesson"]["payment_status"], "paid");
    }
}
