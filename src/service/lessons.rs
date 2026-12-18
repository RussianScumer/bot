//! Отмена урока, «не смогу прийти» и материалы: проверки, запись в базу и уведомления.
//! Экранов здесь нет.

use super::{Refusal, kind_from_mime, locked, now_utc, upload_filename};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{Attendance, DraftKind, LessonDetails, LessonStatus, MaterialKind, Student};
use crate::{notify, storage, text};
use anyhow::Result;
use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Сколько ждать следующего материала: забытый черновик не должен навсегда
/// перехватывать сообщения репетитора.
const DRAFT_MINUTES: i64 = 30;

/// Ответ нажавшему: текст и дошло ли сообщение.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reply {
    pub message: &'static str,
    pub delivered: bool,
}

/// Что отменено.
#[derive(Debug, Clone)]
pub struct Cancelled {
    /// Выбранный урок, как он был до отмены.
    pub lesson: LessonDetails,
    /// Местные начала отменённых уроков, по порядку.
    pub starts: Vec<NaiveDateTime>,
    /// `text::lessons_summary(&starts, &[])`.
    pub summary: String,
    pub delivered: bool,
}

impl Cancelled {
    /// Текст репетитору, как его показывает бот.
    pub fn done_text(&self) -> String {
        let done = match self.starts.len() {
            1 => "Урок отменён",
            _ => "Уроки отменены",
        };
        let mut done = format!("{done}. {}: {}", self.lesson.title, self.summary);
        if !self.delivered {
            done.push_str("\nУченику сообщение не доставлено");
        }
        done
    }
}

pub fn draft_expires(config: &Config) -> DateTime<Utc> {
    now_utc(config) + TimeDelta::minutes(DRAFT_MINUTES)
}

/// Отменяет урок или все следующие уроки серии и уведомляет учеников урока.
pub async fn cancel(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Result<Cancelled, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    // Серия отменяется с выбранного урока: прошедшие уроки уже были, их не трогаем.
    // У разового урока серии нет, и `whole_series` (его мог подделать клиент) не важен.
    let starts = match lesson.series_id {
        Some(series_id) if whole_series => db.cancel_series(series_id, lesson.starts_at).await?,
        _ if db.cancel_lesson(lesson.id).await? => vec![lesson.starts_at],
        _ => Vec::new(),
    };
    if starts.is_empty() {
        // Урок успели отменить между проверкой и запросом.
        return Ok(Err(Refusal::Locked("Урок уже отменён")));
    }

    let starts: Vec<_> = starts.into_iter().map(|at| config.local(at)).collect();
    let summary = text::lessons_summary(&starts, &[]);
    let notice = match starts.len() {
        1 => format!("Урок отменён: {summary}"),
        _ => format!("Уроки отменены: {summary}"),
    };
    let recipients = db.lesson_recipients(lesson.id).await?;
    let delivered = notify::send_all(bot, &recipients, &notice).await;
    Ok(Ok(Cancelled {
        lesson,
        starts,
        summary,
        delivered,
    }))
}

/// Отметка репетитора о посещении: ставит, меняет или снимает (`None`) у прошедшего
/// активного урока. Единая точка для бот-кнопки и web-роута. Впервые отмеченный
/// пропуск уведомляет родителей ученика; у группового урока — родителей всех
/// активных участников.
pub async fn set_attendance(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    mark: Option<Attendance>,
) -> Result<Result<(), Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if lesson.status == LessonStatus::Cancelled {
        return Ok(Err(Refusal::Locked("Урок отменён")));
    }
    if lesson.ends_at > now_utc(config) {
        return Ok(Err(Refusal::Locked("Урок ещё не прошёл")));
    }
    if !db.set_attendance(lesson_id, mark).await? {
        // Урок успели отменить между проверкой и запросом.
        return Ok(Err(Refusal::Locked("Урок отменён")));
    }
    // Родителям — только впервые отмеченный пропуск: повторный absent не уведомляет.
    if mark == Some(Attendance::Absent) && lesson.attendance != Some(Attendance::Absent) {
        absence_notice(bot, config, db, &lesson).await?;
    }
    Ok(Ok(()))
}

/// Сообщение родителям о пропуске. У группового урока получатели — родители всех
/// активных участников (каждый родитель один раз), текст про урок, не про ребёнка.
/// Недошедшее только логируется.
async fn absence_notice(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson: &LessonDetails,
) -> Result<()> {
    let moment = text::moment(config.local(lesson.starts_at));
    let (recipients, text) = if let Some(group_id) = lesson.group_id {
        let mut recipients: Vec<i64> = Vec::new();
        for id in db.group_member_ids(group_id).await? {
            if db.student_by_id(id).await?.is_some_and(|s| s.active) {
                for user_id in db.parents_of_student(id).await? {
                    if !recipients.contains(&user_id) {
                        recipients.push(user_id);
                    }
                }
            }
        }
        (
            recipients,
            format!("❌ Отмечен пропуск урока {}: {moment}", lesson.title),
        )
    } else if let Some(student_id) = lesson.student_id {
        let Some(student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
            return Ok(());
        };
        (
            db.parents_of_student(student_id).await?,
            format!("❌ {} пропустил урок: {moment}", student.name),
        )
    } else {
        return Ok(());
    };
    notify::send_all(bot, &recipients, &text).await;
    Ok(())
}

/// «Не смогу прийти» от ученика: предупреждение сохраняется в базе — одно на пару
/// (урок, ученик). Репетитор получает сообщение с кнопкой карточки урока только при
/// первом предупреждении; повторное нажатие получает отказ «уже сообщили» и ничего
/// не шлёт. Отменять или переносить урок решает сам репетитор.
pub async fn cant_come(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Result<Reply, Refusal>> {
    // Чужой урок для ученика выглядит так же, как несуществующий.
    if !db
        .lesson_recipients(lesson_id)
        .await?
        .contains(&student.user_id)
    {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if locked(config, &lesson).is_some() {
        return Ok(Err(Refusal::Locked("Этот урок уже прошёл или отменён")));
    }
    // Предупреждение хранится в lesson_warnings (INSERT OR IGNORE): повторное
    // нажатие не шлёт репетитору второе сообщение — защита от спама.
    if !db
        .add_lesson_warning(lesson_id, student.id, now_utc(config))
        .await?
    {
        return Ok(Err(Refusal::Locked(
            "Вы уже сообщили, что не сможете прийти на этот урок",
        )));
    }
    let moment = text::moment(config.local(lesson.starts_at));
    let text = if lesson.group_id.is_some() {
        format!(
            "{} ({}) не сможет прийти: {moment}",
            student.name, lesson.title
        )
    } else {
        format!("{} не сможет прийти: {moment}", student.name)
    };
    // Та же кнопка, что у бота (keyboards::button); она часть уведомления.
    let keyboard = InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback(
        "Открыть урок",
        Action::OpenLesson { lesson_id }.to_string(),
    )]]);
    Ok(Ok(
        if notify::send_with(bot, config.id, text, keyboard).await {
            Reply {
                message: "Репетитор получил сообщение",
                delivered: true,
            }
        } else {
            Reply {
                message: "Не удалось передать сообщение, напишите репетитору сами",
                delivered: false,
            }
        },
    ))
}

/// Присылает материалы урока репетитору или ученику урока (`student`).
pub async fn send_materials(
    bot: &Bot,
    config: &Config,
    db: &Db,
    user_id: i64,
    student: Option<&Student>,
    lesson_id: i64,
) -> Result<Result<Reply, Refusal>> {
    // Чужой урок для ученика выглядит так же, как несуществующий.
    if db.lesson(lesson_id).await?.is_none() {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    if let Some(student) = student
        && !db
            .lesson_recipients(lesson_id)
            .await?
            .contains(&student.user_id)
    {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    let materials = db.materials(lesson_id).await?;
    if materials.is_empty() {
        return Ok(Err(Refusal::NotFound("Материалов нет")));
    }
    Ok(Ok(
        if notify::send_materials(bot, config, user_id, lesson_id, &materials).await {
            Reply {
                message: "Материалы отправлены",
                delivered: true,
            }
        } else {
            Reply {
                message: "Не все материалы удалось отправить",
                delivered: false,
            }
        },
    ))
}

/// Начинает черновик материалов: следующие сообщения репетитора пойдут к этому уроку.
pub async fn start_materials(
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Result<LessonDetails, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Materials,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(lesson))
}

/// Загрузка файла материала из браузера: живой черновик материалов этого урока,
/// разрешённый тип и размер, запись в базу. Файл уже сохранён на диск; при отказе
/// он удаляется, чтобы не оставлять сироту. Возвращает id строки.
pub async fn add_material_file(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    filename: &str,
    mime: &str,
    stored: &mut storage::Stored,
    text: Option<&str>,
) -> Result<Result<i64, Refusal>> {
    if let Err(refusal) = material_target(config, db, lesson_id).await? {
        return Ok(Err(refusal));
    }
    let id = db
        .add_material_file(
            lesson_id,
            kind_from_mime(mime),
            upload_filename(filename),
            mime,
            stored.size as i64,
            &stored.name,
            text,
            now_utc(config),
        )
        .await?;
    stored.keep();
    // Пока репетитор присылает материалы, черновик не истекает.
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Materials,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(id))
}

/// Проверки загрузки материала: урок существует, не заперт, у репетитора живой
/// черновик материалов этого урока.
async fn material_target(config: &Config, db: &Db, lesson_id: i64) -> Result<Result<(), Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    if db.draft(config.id, now_utc(config)).await? != Some((lesson_id, DraftKind::Materials)) {
        return Ok(Err(Refusal::Locked("Черновик не начат или устарел")));
    }
    Ok(Ok(()))
}

/// Текстовый материал из браузера: те же проверки черновика, что у файла.
/// Возвращает id строки.
pub async fn add_material_text(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    text: &str,
) -> Result<Result<i64, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    if db.draft(config.id, now_utc(config)).await? != Some((lesson_id, DraftKind::Materials)) {
        return Ok(Err(Refusal::Locked("Черновик не начат или устарел")));
    }
    db.add_material(
        lesson_id,
        MaterialKind::Text,
        None,
        None,
        Some(text),
        now_utc(config),
    )
    .await?;
    // add_material возвращает счётчик, а ответу нужен id: берём последнюю строку
    // списка (ORDER BY id). Черновик один на репетитора, как и в боте, — между
    // вставкой и выборкой другой материал того же урока не добавляется.
    let id = db
        .materials(lesson_id)
        .await?
        .last()
        .expect("материал только что добавлен")
        .id;
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Materials,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(id))
}

/// «Готово» репетитора в браузере: черновик заканчивается, материалы уйдут
/// с напоминаниями — уведомление не шлём, как `bot::materials::done`.
pub async fn finish_materials(
    config: &Config,
    db: &Db,
    _lesson_id: i64,
) -> Result<Result<(), Refusal>> {
    db.end_draft(config.id).await?;
    Ok(Ok(()))
}

/// Удаляет материалы урока вместе с файлами на диске. Возвращает, сколько удалено.
pub async fn clear_materials(
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Result<u64, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    let paths = db.material_paths(lesson_id).await?;
    let removed = db.clear_materials(lesson_id).await?;
    for name in paths {
        storage::remove(&config.uploads_dir, &name).await?;
    }
    Ok(Ok(removed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::Booking;
    use crate::models::{MaterialKind, User, Who};
    use crate::schedule::Interval;
    use crate::service::booking;
    use crate::web::testing;
    use axum::http::{Method, StatusCode};
    use serde_json::json;
    use std::sync::{Arc, Mutex, RwLock};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-lessons-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            behavior: RwLock::new(BehaviorSettings::test_default()),
            id: 1,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        }
    }

    /// Бот, который никуда не дозвонится: сообщение не доставляется сразу.
    fn bot() -> Bot {
        Bot::new("0:test").set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap())
    }

    fn tomorrow(h: u32) -> NaiveDateTime {
        config()
            .now()
            .naive_local()
            .date()
            .succ_opt()
            .unwrap()
            .and_hms_opt(h, 0, 0)
            .unwrap()
    }

    async fn student(db: &Db, id: i64, name: &str) -> Student {
        db.upsert_user(&User {
            id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
        db.add_student(id, name, None).await.unwrap()
    }

    /// Урок ученика: его id.
    async fn lesson_of(db: &Db, student: &Student, start: NaiveDateTime) -> i64 {
        booking::commit(
            &bot(),
            &config(),
            db,
            Who::Student(student.id),
            start,
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id
    }

    /// Прошедший урок (кончился `hours_ago` часов назад): отметки ставятся только у таких.
    async fn past_lesson(db: &Db, who: Who, hours_ago: i64) -> i64 {
        let start = now_utc(&config()) - TimeDelta::hours(hours_ago + 1);
        let Booking::Added(lessons) = db
            .add_lessons(who, &[Interval::new(start, start + TimeDelta::hours(1))])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        lessons[0].id
    }

    #[tokio::test]
    async fn cancel_like_the_bot() {
        let (db, path) = open("cancel").await;
        let (config, bot) = (config(), bot());
        let group = db.upsert_group("Python").await.unwrap();
        let ids: Vec<i64> = booking::commit(
            &bot,
            &config,
            &db,
            Who::Group(group.id),
            tomorrow(10),
            3,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons
        .iter()
        .map(|l| l.id)
        .collect();
        let (a, b) = (ids[0], ids[1]);

        let missing = cancel(&bot, &config, &db, a + 100, false).await.unwrap();
        assert_eq!(missing.err(), Some(Refusal::NotFound("Урок не найден")));

        let one = cancel(&bot, &config, &db, a, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(one.starts, vec![tomorrow(10)]);
        assert!(one.delivered);
        assert!(one.done_text().starts_with("Урок отменён. 👥 "));

        let again = cancel(&bot, &config, &db, a, false).await.unwrap();
        assert_eq!(again.err(), Some(Refusal::Locked("Урок отменён")));

        let rest = cancel(&bot, &config, &db, b, true)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(rest.starts.len(), 2);
        assert!(rest.done_text().starts_with("Уроки отменены. "));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn cancel_reports_undelivered() {
        let (db, path) = open("undelivered").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        let cancelled = cancel(&bot, &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(!cancelled.delivered);
        assert!(
            cancelled
                .done_text()
                .ends_with("\nУченику сообщение не доставлено")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn cant_come_checks_like_the_bot() {
        let (db, path) = open("cant-come").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;

        let stranger = cant_come(&bot, &config, &db, &ivan, foreign).await.unwrap();
        assert_eq!(stranger.err(), Some(Refusal::NotFound("Урок не найден")));

        let sent = cant_come(&bot, &config, &db, &ivan, own)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            sent,
            Reply {
                message: "Не удалось передать сообщение, напишите репетитору сами",
                delivered: false,
            }
        );

        cancel(&bot, &config, &db, own, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let late = cant_come(&bot, &config, &db, &ivan, own).await.unwrap();
        assert_eq!(
            late.err(),
            Some(Refusal::Locked("Этот урок уже прошёл или отменён"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn materials_send_and_start() {
        let (db, path) = open("materials").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let gone = Some(Refusal::NotFound("Урок не найден"));

        let missing = send_materials(&bot, &config, &db, 1, Some(&ivan), id + 100)
            .await
            .unwrap();
        assert_eq!(missing.err(), gone);
        let foreign = send_materials(&bot, &config, &db, 2, Some(&other), id)
            .await
            .unwrap();
        assert_eq!(foreign.err(), gone);
        let empty = send_materials(&bot, &config, &db, 1, Some(&ivan), id).await.unwrap();
        assert_eq!(empty.err(), Some(Refusal::NotFound("Материалов нет")));

        let started = start_materials(&config, &db, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(started.id, id);
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Materials))
        );

        db.add_material(
            id,
            MaterialKind::Text,
            None,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let sent = send_materials(&bot, &config, &db, 1, Some(&ivan), id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            sent,
            Reply {
                message: "Не все материалы удалось отправить",
                delivered: false,
            }
        );

        let missing = start_materials(&config, &db, id + 100).await.unwrap();
        assert_eq!(missing.err(), gone);
        cancel(&bot, &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let late = start_materials(&config, &db, id).await.unwrap();
        assert_eq!(late.err(), Some(Refusal::Locked("Урок отменён")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attendance_set_change_clear() {
        let (db, path) = open("attendance").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let id = past_lesson(&db, Who::Student(ivan.id), 1).await;
        assert_eq!(db.lesson(id).await.unwrap().unwrap().attendance, None);
        set_attendance(&bot, &config, &db, id, Some(Attendance::Attended))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().attendance,
            Some(Attendance::Attended)
        );
        // смена
        set_attendance(&bot, &config, &db, id, Some(Attendance::Absent))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().attendance,
            Some(Attendance::Absent)
        );
        // снятие
        set_attendance(&bot, &config, &db, id, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.lesson(id).await.unwrap().unwrap().attendance, None);
        // групповой урок тоже отмечается (другое окно, чтобы не пересечься с уроком Ивана)
        let group = db.upsert_group("Python").await.unwrap();
        let gid = past_lesson(&db, Who::Group(group.id), 3).await;
        set_attendance(&bot, &config, &db, gid, Some(Attendance::Absent))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.lesson(gid).await.unwrap().unwrap().attendance,
            Some(Attendance::Absent)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attendance_refusals() {
        let (db, path) = open("attendance-refusals").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let future = lesson_of(&db, &ivan, tomorrow(11)).await;
        // несуществующий
        assert_eq!(
            set_attendance(&bot, &config, &db, future + 100, Some(Attendance::Attended))
                .await
                .unwrap()
                .err(),
            Some(Refusal::NotFound("Урок не найден"))
        );
        // будущий
        assert_eq!(
            set_attendance(&bot, &config, &db, future, Some(Attendance::Attended))
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Урок ещё не прошёл"))
        );
        // идущий сейчас: начался, но не кончился
        let start = now_utc(&config) - TimeDelta::minutes(30);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let ongoing = lessons[0].id;
        assert_eq!(
            set_attendance(&bot, &config, &db, ongoing, Some(Attendance::Attended))
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Урок ещё не прошёл"))
        );
        // отменённый
        cancel(&bot, &config, &db, future, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            set_attendance(&bot, &config, &db, future, Some(Attendance::Attended))
                .await
                .unwrap()
                .err(),
            Some(Refusal::Locked("Урок отменён"))
        );
        // отказы ничего не отметили
        assert!(
            db.lesson(future)
                .await
                .unwrap()
                .unwrap()
                .attendance
                .is_none()
        );
        assert!(
            db.lesson(ongoing)
                .await
                .unwrap()
                .unwrap()
                .attendance
                .is_none()
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attendance_notifies_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("attendance-notify", testing::send_stub(log.clone()).await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let olga = testing::parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let web = state
            .db
            .create_web_parent("Павел", "+7 999 111-22-33")
            .await
            .unwrap()
            .unwrap();
        state.db.link_child(web.parent.id, ivan.id).await.unwrap();
        let id = past_lesson(&state.db, Who::Student(ivan.id), 1).await;
        let moment =
            text::moment(config.local(state.db.lesson(id).await.unwrap().unwrap().starts_at));
        let uri = format!("/api/lessons/{id}/attendance");
        let notice = format!("❌ Иван пропустил урок: {moment}");

        // Первый пропуск: сообщение только Telegram-родителю (web-родитель пропущен,
        // ученику и репетитору не ушло).
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"attendance": "absent"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(testing::sent(&log), vec![(55, notice.clone())]);

        // Отметка «был»: без уведомления.
        log.lock().unwrap().clear();
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"attendance": "attended"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(testing::sent(&log).is_empty());

        // Смена attended → absent: снова уведомление.
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"attendance": "absent"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(testing::sent(&log), vec![(55, notice.clone())]);

        // Повторный absent и снятие отметки: тишина.
        log.lock().unwrap().clear();
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"attendance": "absent"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(testing::sent(&log).is_empty());
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"attendance": null})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(testing::sent(&log).is_empty());
    }

    #[tokio::test]
    async fn group_absence_notifies_all_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app = testing::app_with_api(
            "group-absence-notify",
            testing::send_stub(log.clone()).await,
        )
        .await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let petr = testing::student(&state.db, 43, "Пётр").await;
        let sidor = testing::student(&state.db, 44, "Сидор").await;
        let olga = testing::parent(&state.db, 55, "Ольга").await;
        let maria = testing::parent(&state.db, 56, "Мария").await;
        let pavel = testing::parent(&state.db, 57, "Павел").await;
        // Ольга — родитель двоих детей в группе: должна получить одно сообщение.
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.link_child(olga.id, petr.id).await.unwrap();
        state.db.link_child(maria.id, petr.id).await.unwrap();
        state.db.link_child(pavel.id, sidor.id).await.unwrap();
        // Сидор неактивен: его родитель уведомления не получает.
        state.db.deactivate_student(sidor.user_id).await.unwrap();
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        state.db.toggle_member(group.id, sidor.id).await.unwrap();
        let id = past_lesson(&state.db, Who::Group(group.id), 3).await;
        let moment =
            text::moment(config.local(state.db.lesson(id).await.unwrap().unwrap().starts_at));

        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/lessons/{id}/attendance"),
            Some(testing::TUTOR_ID),
            Some(json!({"attendance": "absent"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let messages = testing::sent(&log);
        assert_eq!(messages.len(), 2);
        let mut ids: Vec<i64> = messages.iter().map(|(id, _)| *id).collect();
        ids.sort();
        assert_eq!(ids, vec![55, 56]);
        // Текст про урок, без имён детей; каждому родителю — один раз.
        let notice = format!("❌ Отмечен пропуск урока 👥 Python: {moment}");
        for (_, message) in &messages {
            assert_eq!(message, &notice);
            assert!(!message.contains("Иван"));
            assert!(!message.contains("Пётр"));
        }
    }

    #[tokio::test]
    async fn cant_come_stores_warning_and_notifies_once() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("cant-come-warn", testing::send_stub(log.clone()).await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let id = testing::book(state, Who::Student(ivan.id), testing::tomorrow(config, 10)).await;
        log.lock().unwrap().clear(); // уведомление о записи урока не часть этой проверки
        let moment =
            text::moment(config.local(state.db.lesson(id).await.unwrap().unwrap().starts_at));
        let notice = format!("Иван не сможет прийти: {moment}");

        // Первое нажатие: предупреждение в базе, репетитору ровно одно сообщение с кнопкой.
        let first = cant_come(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            first,
            Reply {
                message: "Репетитор получил сообщение",
                delivered: true,
            }
        );
        assert_eq!(testing::sent(&log), vec![(testing::TUTOR_ID, notice.clone())]);
        assert_eq!(
            log.lock().unwrap()[0]["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
            format!("ls:{id}")
        );
        assert!(state.db.lesson_warning_exists(id, ivan.id).await.unwrap());
        let warning = state.db.lesson_warning(id, ivan.id).await.unwrap().unwrap();
        assert_eq!(warning.lesson_id, id);
        assert_eq!(warning.student_id, ivan.id);
        assert_eq!(warning.warned_at.timestamp_subsec_nanos(), 0);

        // Повторные нажатия: отказ ученику, второго сообщения нет, время сохранено.
        for _ in 0..2 {
            let again = cant_come(&state.bot, config, &state.db, &ivan, id)
                .await
                .unwrap();
            assert_eq!(
                again.err(),
                Some(Refusal::Locked(
                    "Вы уже сообщили, что не сможете прийти на этот урок"
                ))
            );
        }
        assert_eq!(testing::sent(&log), vec![(testing::TUTOR_ID, notice)]);
        assert_eq!(
            state.db.lesson_warning(id, ivan.id).await.unwrap().unwrap(),
            warning
        );
    }

    #[tokio::test]
    async fn cant_come_group_warning_per_student() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("cant-come-group", testing::send_stub(log.clone()).await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let petr = testing::student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let id = testing::book(state, Who::Group(group.id), testing::tomorrow(config, 12)).await;
        log.lock().unwrap().clear();
        let moment =
            text::moment(config.local(state.db.lesson(id).await.unwrap().unwrap().starts_at));
        let repeat = Some(Refusal::Locked(
            "Вы уже сообщили, что не сможете прийти на этот урок",
        ));

        // Каждый участник предупреждает сам: по одному сообщению на участника.
        let first = cant_come(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(first.delivered);
        assert_eq!(
            testing::sent(&log),
            vec![(
                testing::TUTOR_ID,
                format!("Иван (👥 Python) не сможет прийти: {moment}")
            )]
        );
        let again = cant_come(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap();
        assert_eq!(again.err(), repeat);
        assert_eq!(testing::sent(&log).len(), 1);

        // Пётр ещё не предупреждал: его первое нажатие уведомляет, повтор — нет.
        let petr_first = cant_come(&state.bot, config, &state.db, &petr, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(petr_first.delivered);
        let messages = testing::sent(&log);
        assert_eq!(messages.len(), 2);
        assert_eq!(
            messages[1],
            (
                testing::TUTOR_ID,
                format!("Пётр (👥 Python) не сможет прийти: {moment}")
            )
        );
        assert!(state.db.lesson_warning_exists(id, ivan.id).await.unwrap());
        assert!(state.db.lesson_warning_exists(id, petr.id).await.unwrap());
        let petr_again = cant_come(&state.bot, config, &state.db, &petr, id)
            .await
            .unwrap();
        assert_eq!(petr_again.err(), repeat);
        assert_eq!(testing::sent(&log).len(), 2);
    }

    #[tokio::test]
    async fn cant_come_refusals_store_no_warning() {
        let (db, path) = open("cant-come-refusals").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;
        let gone = Some(Refusal::NotFound("Урок не найден"));

        // Чужой и несуществующий урок: отказ, предупреждения нет.
        assert_eq!(
            cant_come(&bot, &config, &db, &ivan, foreign)
                .await
                .unwrap()
                .err(),
            gone
        );
        assert_eq!(
            cant_come(&bot, &config, &db, &ivan, own + 100)
                .await
                .unwrap()
                .err(),
            gone
        );
        assert!(!db.lesson_warning_exists(foreign, ivan.id).await.unwrap());
        assert!(!db.lesson_warning_exists(own, ivan.id).await.unwrap());

        // Отменённый урок: отказ блокировки, предупреждения нет.
        cancel(&bot, &config, &db, own, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let locked_text = Some(Refusal::Locked("Этот урок уже прошёл или отменён"));
        assert_eq!(
            cant_come(&bot, &config, &db, &ivan, own)
                .await
                .unwrap()
                .err(),
            locked_text
        );
        assert!(!db.lesson_warning_exists(own, ivan.id).await.unwrap());

        // Прошедший урок: тот же отказ, предупреждения нет.
        let past = past_lesson(&db, Who::Student(ivan.id), 1).await;
        assert_eq!(
            cant_come(&bot, &config, &db, &ivan, past)
                .await
                .unwrap()
                .err(),
            locked_text
        );
        assert!(!db.lesson_warning_exists(past, ivan.id).await.unwrap());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn cant_come_undelivered_still_warns_once() {
        let (db, path) = open("cant-come-undelivered").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Бот недостижим: сообщение не дошло, но предупреждение сохранено.
        let first = cant_come(&bot, &config, &db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            first,
            Reply {
                message: "Не удалось передать сообщение, напишите репетитору сами",
                delivered: false,
            }
        );
        assert!(db.lesson_warning_exists(id, ivan.id).await.unwrap());

        // Повторное нажатие не повторяет отправку: ученик уже сообщил.
        let again = cant_come(&bot, &config, &db, &ivan, id).await.unwrap();
        assert_eq!(
            again.err(),
            Some(Refusal::Locked(
                "Вы уже сообщили, что не сможете прийти на этот урок"
            ))
        );
        let _ = std::fs::remove_file(&path);
    }
}
