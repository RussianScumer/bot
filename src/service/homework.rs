//! Домашнее задание и сдача работ: проверки, запись в базу и уведомления.
//! Экранов здесь нет.

use super::{Refusal, save_upload};
use super::lessons::{Reply, draft_expires};
use super::now_utc;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{DraftKind, LessonDetails, LessonStatus, Material, MaterialKind, Student};
use crate::{notify, storage, text};
use anyhow::Result;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Почему урок нельзя задавать/сдавать ДЗ; `None` — можно. В отличие от `locked`,
/// прошедший урок разрешён: ДЗ делается после урока. Блокирует только отмена.
pub fn homework_locked(_config: &Config, lesson: &LessonDetails) -> Option<&'static str> {
    if lesson.status == LessonStatus::Cancelled {
        Some("Урок отменён")
    } else {
        None
    }
}

/// Начинает черновик задания: следующие сообщения репетитора пойдут к этому уроку.
pub async fn start_homework(
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Result<LessonDetails, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Homework,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(lesson))
}

/// Загрузка файла задания из браузера: живой черновик задания этого урока,
/// разрешённый тип и размер, запись на диск и в базу. Возвращает id строки.
pub async fn add_homework_file(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    filename: &str,
    mime: &str,
    bytes: &[u8],
    text: Option<&str>,
) -> Result<Result<i64, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    if db.draft(config.id, now_utc(config)).await? != Some((lesson_id, DraftKind::Homework)) {
        return Ok(Err(Refusal::Locked("Черновик не начат или устарел")));
    }
    let (filename, kind, stored) = match save_upload(config, filename, mime, bytes).await? {
        Ok(saved) => saved,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let id = db
        .add_homework_file(
            lesson_id,
            kind,
            filename,
            mime,
            stored.size as i64,
            &stored.name,
            text,
            now_utc(config),
        )
        .await?;
    // Пока репетитор присылает задание, черновик не истекает.
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Homework,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(id))
}

/// Текстовое задание из браузера: те же проверки черновика, что у файла.
/// Возвращает id строки.
pub async fn add_homework_text(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    text: &str,
) -> Result<Result<i64, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    if db.draft(config.id, now_utc(config)).await? != Some((lesson_id, DraftKind::Homework)) {
        return Ok(Err(Refusal::Locked("Черновик не начат или устарел")));
    }
    db.add_homework(lesson_id, MaterialKind::Text, None, Some(text), now_utc(config))
        .await?;
    // add_homework возвращает счётчик, а ответу нужен id: берём последнюю строку
    // списка (ORDER BY id). Черновик один на репетитора, как и в боте, — между
    // вставкой и выборкой другое задание того же урока не добавляется.
    let id = db
        .homework(lesson_id)
        .await?
        .last()
        .expect("задание только что добавлено")
        .id;
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Homework,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(id))
}

/// Присылает задание урока репетитору или ученику урока (`student`).
pub async fn send_homework(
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
    let homework = db.homework(lesson_id).await?;
    if homework.is_empty() {
        return Ok(Err(Refusal::NotFound("Задания нет")));
    }
    Ok(Ok(
        if notify::send_materials(bot, &config.uploads_dir, user_id, &homework).await {
            Reply {
                message: "Задание отправлено",
                delivered: true,
            }
        } else {
            Reply {
                message: "Не всё задание удалось отправить",
                delivered: false,
            }
        },
    ))
}

/// При «Готово» репетитора: каждому получателю урока одно сообщение о задании
/// с кнопкой «📝 ДЗ». Возвращает, дошло ли всем; пустой список — тоже `true`.
/// Урока нет — `false`.
pub async fn assign_notice(bot: &Bot, config: &Config, db: &Db, lesson_id: i64) -> Result<bool> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(false);
    };
    let moment = text::moment(config.local(lesson.starts_at));
    let text = format!("К уроку {moment} задано домашнее задание");
    // Та же кнопка, что у бота (keyboards::button); она часть уведомления.
    let keyboard = InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback(
        "📝 ДЗ",
        Action::ShowHomework { lesson_id }.to_string(),
    )]]);
    let mut delivered = true;
    for user_id in db.lesson_recipients(lesson_id).await? {
        delivered &= notify::send_with(bot, user_id, &text, keyboard.clone()).await;
    }
    Ok(delivered)
}

/// «Готово» репетитора в браузере: черновик заканчивается, ученики получают
/// уведомление о задании, как `bot::homework::done`. Проверок урока нет — как у бота.
pub async fn finish_homework(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Result<(), Refusal>> {
    db.end_draft(config.id).await?;
    if db.homework_count(lesson_id).await? > 0 {
        // Недошедшее уведомление уже залогировано; результат доставки не показываем.
        assign_notice(bot, config, db, lesson_id).await?;
    }
    Ok(Ok(()))
}

/// Удаляет задание урока вместе с файлами на диске. Возвращает, сколько удалено.
pub async fn clear_homework(
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Result<u64, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    let paths = db.homework_paths(lesson_id).await?;
    let removed = db.clear_homework(lesson_id).await?;
    for name in paths {
        storage::remove(&config.uploads_dir, &name).await?;
    }
    Ok(Ok(removed))
}

/// Начинает черновик сдачи: следующие сообщения ученика станут его работами к уроку.
pub async fn start_submission(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Result<LessonDetails, Refusal>> {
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
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    db.start_draft(
        student.user_id,
        lesson_id,
        DraftKind::Submission,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(lesson))
}

/// Загрузка файла работы из браузера: живой черновик сдачи этого урока у ученика,
/// разрешённый тип и размер, запись на диск и в базу. Возвращает id строки.
pub async fn add_work_file(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
    filename: &str,
    mime: &str,
    bytes: &[u8],
    text: Option<&str>,
) -> Result<Result<i64, Refusal>> {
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
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    if db.draft(student.user_id, now_utc(config)).await?
        != Some((lesson_id, DraftKind::Submission))
    {
        return Ok(Err(Refusal::Locked("Черновик не начат или устарел")));
    }
    let (filename, kind, stored) = match save_upload(config, filename, mime, bytes).await? {
        Ok(saved) => saved,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let id = db
        .add_work_file(
            lesson_id,
            student.id,
            kind,
            filename,
            mime,
            stored.size as i64,
            &stored.name,
            text,
            now_utc(config),
        )
        .await?;
    // Пока ученик присылает работы, черновик не истекает.
    db.start_draft(
        student.user_id,
        lesson_id,
        DraftKind::Submission,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(id))
}

/// Текстовая работа из браузера: те же проверки черновика, что у файла.
/// Возвращает id строки.
pub async fn add_work_text(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
    text: &str,
) -> Result<Result<i64, Refusal>> {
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
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    if db.draft(student.user_id, now_utc(config)).await?
        != Some((lesson_id, DraftKind::Submission))
    {
        return Ok(Err(Refusal::Locked("Черновик не начат или устарел")));
    }
    db.add_work(
        lesson_id,
        student.id,
        MaterialKind::Text,
        None,
        Some(text),
        now_utc(config),
    )
    .await?;
    // add_work возвращает счётчик, а ответу нужен id: берём последнюю строку
    // списка ученика (ORDER BY id). Черновик сдачи один на ученика, как и в боте, —
    // между вставкой и выборкой другая его работа не добавляется.
    let id = db
        .student_works(lesson_id, student.id)
        .await?
        .last()
        .expect("работа только что добавлена")
        .id;
    db.start_draft(
        student.user_id,
        lesson_id,
        DraftKind::Submission,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(id))
}

/// Конец сдачи: стирает черновик; если работы у ученика есть — уведомляет репетитора
/// одним сообщением с кнопкой карточки урока, а родителей ученика — тем же текстом
/// с emoji, без кнопки.
pub async fn finish_submission(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Result<Reply, Refusal>> {
    // Те же проверки, что у start_submission: кнопка могла пролежать долго.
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
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    db.end_draft(student.user_id).await?;
    let count = db.student_work_count(lesson_id, student.id).await?;
    if count == 0 {
        return Ok(Ok(Reply {
            message: "Вы ничего не прикрепили",
            delivered: true,
        }));
    }
    let moment = text::moment(config.local(lesson.starts_at));
    let text = if lesson.group_id.is_some() {
        format!(
            "{} ({}) сдал ДЗ к уроку {moment}",
            student.name, lesson.title
        )
    } else {
        format!("{} сдал ДЗ к уроку {moment}", student.name)
    };
    // Та же кнопка, что у бота (keyboards::button); она часть уведомления.
    let keyboard = InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback(
        "Открыть урок",
        Action::OpenLesson { lesson_id }.to_string(),
    )]]);
    // Родителям — тот же текст с emoji, без кнопки; недошедшее только логируется.
    let parent_text = format!("📝 {text}");
    let delivered = notify::send_with(bot, config.id, text, keyboard).await;
    notify::send_all(bot, &db.parents_of_student(student.id).await?, &parent_text).await;
    Ok(Ok(Reply {
        message: "Работы отправлены репетитору",
        delivered,
    }))
}

/// Удаляет работы одного ученика у урока вместе с файлами на диске.
/// Возвращает, сколько удалено.
pub async fn clear_student_works(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Result<u64, Refusal>> {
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
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    let paths = db.student_work_paths(lesson_id, student.id).await?;
    let removed = db.clear_student_works(lesson_id, student.id).await?;
    for name in paths {
        storage::remove(&config.uploads_dir, &name).await?;
    }
    Ok(Ok(removed))
}

/// Присылает работы: репетитору все с группировкой по ученику, ученику только свои.
pub async fn send_works(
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
    let delivered = if let Some(student) = student {
        let works = db.student_works(lesson_id, student.id).await?;
        if works.is_empty() {
            return Ok(Err(Refusal::NotFound("Работ нет")));
        }
        notify::send_materials(bot, &config.uploads_dir, user_id, &works).await
    } else {
        let works = db.works(lesson_id).await?;
        if works.is_empty() {
            return Ok(Err(Refusal::NotFound("Работ нет")));
        }
        // База отдаёт работы по имени ученика: chunk_by склеивает только соседей.
        let mut delivered = true;
        for chunk in works.chunk_by(|a, b| a.student_name == b.student_name) {
            delivered &=
                notify::send(bot, user_id, format!("Работа: {}", chunk[0].student_name)).await;
            let materials: Vec<Material> = chunk.iter().map(Material::from).collect();
            delivered &= notify::send_materials(bot, &config.uploads_dir, user_id, &materials).await;
        }
        delivered
    };
    Ok(Ok(if delivered {
        Reply {
            message: "Работы отправлены",
            delivered: true,
        }
    } else {
        Reply {
            message: "Не все работы удалось отправить",
            delivered: false,
        }
    }))
}

/// Комментарий репетитора к сданной работе: обрезка, пустое или None стирает.
/// Непустой комментарий уведомляет родителей ученика, снятие — нет. Параметр
/// config не используется: текст про работу, без момента урока.
pub async fn set_work_comment(
    bot: &Bot,
    config: &Config,
    db: &Db,
    work_id: i64,
    comment: Option<&str>,
) -> Result<Result<(), Refusal>> {
    let _ = config;
    let comment = comment.map(str::trim).filter(|c| !c.is_empty());
    if !db.set_work_comment(work_id, comment).await? {
        return Ok(Err(Refusal::NotFound("Работа не найдена")));
    }
    // Непустой комментарий уведомляет родителей; снятие — нет.
    if let Some(comment) = comment
        && let Some(student_id) = db.work_student(work_id).await?
        && let Some(student) = db.student_by_id(student_id).await?
    {
        let notice = format!("💬 {}: комментарий к работе\n{comment}", student.name);
        notify::send_all(bot, &db.parents_of_student(student_id).await?, &notice).await;
    }
    Ok(Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Booking;
    use crate::models::{MaterialKind, User, Who};
    use crate::schedule::Interval;
    use crate::service::lessons::cancel;
    use crate::service::{booking, now_utc};
    use crate::web::testing;
    use axum::http::{Method, StatusCode};
    use axum::response::IntoResponse;
    use chrono::{NaiveDateTime, NaiveTime, TimeDelta};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-homework-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            id: 1,
            digest_time: None,
            timezone: chrono_tz::UTC,
            reminders: Vec::new(),
            payment_reminders: Vec::new(),
            day_start: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            day_end: NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            step_minutes: 60,
            lesson_minutes: 60,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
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

    /// Поддельный Bot API: принимает sendMessage и записывает тела запросов в журнал;
    /// остальное — ошибка. Образцы: testing::telegram_stub и callback_stub в bot/flow.rs.
    async fn send_stub(log: Arc<Mutex<Vec<Value>>>) -> url::Url {
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
            let log = log.clone();
            async move {
                let path = uri.path().to_ascii_lowercase();
                if path.ends_with("/sendmessage") {
                    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    log.lock().unwrap().push(value);
                    axum::Json(json!({"ok": true, "result": {
                        "message_id": 1, "date": 0, "chat": {"id": 1, "type": "private"}, "text": "",
                    }}))
                    .into_response()
                } else {
                    axum::Json(json!({"ok": false, "error_code": 400, "description": "Bad Request: stub"}))
                        .into_response()
                }
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        url::Url::parse(&format!("http://{addr}/")).unwrap()
    }

    /// Отправленные сообщения как пары (chat_id, text), в порядке отправки.
    fn sent(log: &Arc<Mutex<Vec<Value>>>) -> Vec<(i64, String)> {
        log.lock()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["chat_id"].as_i64().unwrap(),
                    v["text"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn homework_start_and_send() {
        let (db, path) = open("start-and-send").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let gone = Some(Refusal::NotFound("Урок не найден"));

        let missing = send_homework(&bot, &config, &db, 1, Some(&ivan), id + 100)
            .await
            .unwrap();
        assert_eq!(missing.err(), gone);
        let foreign = send_homework(&bot, &config, &db, 2, Some(&other), id).await.unwrap();
        assert_eq!(foreign.err(), gone);
        let empty = send_homework(&bot, &config, &db, 1, Some(&ivan), id).await.unwrap();
        assert_eq!(empty.err(), Some(Refusal::NotFound("Задания нет")));

        let started = start_homework(&config, &db, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(started.id, id);
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Homework))
        );

        // Прошедший урок разрешён: ДЗ делается после урока.
        let start = now_utc(&config) - TimeDelta::days(1);
        let past = Interval::new(start, start + TimeDelta::hours(1));
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let late = start_homework(&config, &db, lessons[0].id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(late.id, lessons[0].id);

        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let sent = send_homework(&bot, &config, &db, 1, Some(&ivan), id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            sent,
            Reply {
                message: "Не всё задание удалось отправить",
                delivered: false,
            }
        );

        let missing = start_homework(&config, &db, id + 100).await.unwrap();
        assert_eq!(missing.err(), gone);
        cancel(&bot, &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let cancelled = start_homework(&config, &db, id).await.unwrap();
        assert_eq!(cancelled.err(), Some(Refusal::Locked("Урок отменён")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submission_checks() {
        let (db, path) = open("submission").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;
        let gone = Some(Refusal::NotFound("Урок не найден"));

        let stranger = start_submission(&config, &db, &ivan, foreign)
            .await
            .unwrap();
        assert_eq!(stranger.err(), gone);
        let missing = start_submission(&config, &db, &ivan, own + 100)
            .await
            .unwrap();
        assert_eq!(missing.err(), gone);

        let started = start_submission(&config, &db, &ivan, own)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(started.id, own);
        assert_eq!(
            db.draft(ivan.user_id, now_utc(&config)).await.unwrap(),
            Some((own, DraftKind::Submission))
        );

        // «Готово» без работ: черновик стёрт, репетитору ничего не уходит.
        let empty = finish_submission(&bot, &config, &db, &ivan, own)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            empty,
            Reply {
                message: "Вы ничего не прикрепили",
                delivered: true,
            }
        );
        assert_eq!(
            db.draft(ivan.user_id, now_utc(&config)).await.unwrap(),
            None
        );

        start_submission(&config, &db, &ivan, own)
            .await
            .unwrap()
            .ok()
            .unwrap();
        db.add_work(
            own,
            ivan.id,
            MaterialKind::Text,
            None,
            Some("Решение"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let sent = finish_submission(&bot, &config, &db, &ivan, own)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            sent,
            Reply {
                message: "Работы отправлены репетитору",
                delivered: false,
            }
        );

        cancel(&bot, &config, &db, own, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let cancelled = start_submission(&config, &db, &ivan, own).await.unwrap();
        assert_eq!(cancelled.err(), Some(Refusal::Locked("Урок отменён")));
        let cancelled = finish_submission(&bot, &config, &db, &ivan, own)
            .await
            .unwrap();
        assert_eq!(cancelled.err(), Some(Refusal::Locked("Урок отменён")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_students_submit_independently() {
        let (db, path) = open("group").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let stranger = student(&db, 3, "Сидор").await;
        let group = db.upsert_group("Python").await.unwrap();
        db.toggle_member(group.id, ivan.id).await.unwrap();
        db.toggle_member(group.id, petr.id).await.unwrap();
        let id = booking::commit(
            &bot,
            &config,
            &db,
            Who::Group(group.id),
            tomorrow(10),
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id;

        // Каждый сдаёт свою работу: черновик и работы свои у каждого ученика.
        for (pupil, work_text) in [(&ivan, "Решение Ивана"), (&petr, "Решение Петра")]
        {
            start_submission(&config, &db, pupil, id)
                .await
                .unwrap()
                .ok()
                .unwrap();
            db.add_work(
                id,
                pupil.id,
                MaterialKind::Text,
                None,
                Some(work_text),
                now_utc(&config),
            )
            .await
            .unwrap();
            let sent = finish_submission(&bot, &config, &db, pupil, id)
                .await
                .unwrap()
                .ok()
                .unwrap();
            assert_eq!(
                sent,
                Reply {
                    message: "Работы отправлены репетитору",
                    delivered: false,
                }
            );
        }

        assert_eq!(db.work_count(id).await.unwrap(), 2);
        assert_eq!(db.student_work_count(id, ivan.id).await.unwrap(), 1);
        assert_eq!(db.student_work_count(id, petr.id).await.unwrap(), 1);
        let works = db.works(id).await.unwrap();
        let names: Vec<&str> = works.iter().map(|w| w.student_name.as_str()).collect();
        assert_eq!(names, vec!["Иван", "Пётр"]);

        // Ученику уходят только его работы.
        let sent = send_works(&bot, &config, &db, ivan.user_id, Some(&ivan), id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            sent,
            Reply {
                message: "Не все работы удалось отправить",
                delivered: false,
            }
        );
        let own = db.student_works(id, ivan.id).await.unwrap();
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].text.as_deref(), Some("Решение Ивана"));

        // Чужой ученик не из группы: урок для него как несуществующий.
        let foreign = send_works(&bot, &config, &db, stranger.user_id, Some(&stranger), id)
            .await
            .unwrap();
        assert_eq!(foreign.err(), Some(Refusal::NotFound("Урок не найден")));
        let foreign = start_submission(&config, &db, &stranger, id).await.unwrap();
        assert_eq!(foreign.err(), Some(Refusal::NotFound("Урок не найден")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn send_works_empty_and_foreign() {
        let (db, path) = open("works-empty").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let gone = Some(Refusal::NotFound("Урок не найден"));

        let empty = send_works(&bot, &config, &db, config.id, None, id).await.unwrap();
        assert_eq!(empty.err(), Some(Refusal::NotFound("Работ нет")));
        let empty = send_works(&bot, &config, &db, ivan.user_id, Some(&ivan), id)
            .await
            .unwrap();
        assert_eq!(empty.err(), Some(Refusal::NotFound("Работ нет")));
        let foreign = send_works(&bot, &config, &db, other.user_id, Some(&other), id)
            .await
            .unwrap();
        assert_eq!(foreign.err(), gone);
        let missing = send_works(&bot, &config, &db, config.id, None, id + 100)
            .await
            .unwrap();
        assert_eq!(missing.err(), gone);

        db.add_work(
            id,
            ivan.id,
            MaterialKind::Text,
            None,
            Some("Решение"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let sent = send_works(&bot, &config, &db, config.id, None, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            sent,
            Reply {
                message: "Не все работы удалось отправить",
                delivered: false,
            }
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn assign_notice_delivery() {
        let (db, path) = open("assign-notice").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Бот недостижим: уведомление ученику не дошло.
        assert!(!assign_notice(&bot, &config, &db, id).await.unwrap());

        // Групповой урок без участников: слать некому, это доставка.
        let group = db.upsert_group("Пустая").await.unwrap();
        let empty_group = booking::commit(
            &bot,
            &config,
            &db,
            Who::Group(group.id),
            tomorrow(13),
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id;
        assert!(
            assign_notice(&bot, &config, &db, empty_group)
                .await
                .unwrap()
        );

        assert!(!assign_notice(&bot, &config, &db, id + 100).await.unwrap());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn work_comment_set_trim_clear() {
        let (db, path) = open("work-comment").await;
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_work(
            id,
            ivan.id,
            MaterialKind::Text,
            None,
            Some("Решение"),
            now_utc(&config()),
        )
        .await
        .unwrap();
        let wid = db.works(id).await.unwrap()[0].id;

        set_work_comment(&bot(), &config(), &db, wid, Some("  Молодец  "))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.works(id).await.unwrap()[0].comment, Some("Молодец".into()));
        // Пустое после обрезки стирает комментарий.
        set_work_comment(&bot(), &config(), &db, wid, Some("   "))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.works(id).await.unwrap()[0].comment, None);
        set_work_comment(&bot(), &config(), &db, wid, Some("Текст"))
            .await
            .unwrap()
            .unwrap();
        set_work_comment(&bot(), &config(), &db, wid, None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.works(id).await.unwrap()[0].comment, None);
        assert_eq!(
            set_work_comment(&bot(), &config(), &db, wid + 100, Some("Текст"))
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound("Работа не найдена")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submission_notifies_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app = testing::app_with_api("submission-notify", send_stub(log.clone()).await).await;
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
        let id = lesson_of(&state.db, &ivan, tomorrow(11)).await;
        let moment =
            text::moment(config.local(state.db.lesson(id).await.unwrap().unwrap().starts_at));
        state
            .db
            .add_work(
                id,
                ivan.id,
                MaterialKind::Text,
                None,
                Some("Решение"),
                now_utc(config),
            )
            .await
            .unwrap();

        // Сдача: сначала репетитору (с кнопкой), затем родителю тот же текст с emoji.
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/lessons/{id}/homework/finish"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"message": "Работы отправлены репетитору"}));
        assert_eq!(
            sent(&log),
            vec![
                (testing::TUTOR_ID, format!("Иван сдал ДЗ к уроку {moment}")),
                (55, format!("📝 Иван сдал ДЗ к уроку {moment}")),
            ]
        );
        // У родительского сообщения нет кнопки.
        let entries = log.lock().unwrap().clone();
        let parent = entries
            .iter()
            .find(|v| v["chat_id"].as_i64() == Some(55))
            .unwrap();
        assert!(parent.get("reply_markup").is_none());

        // Урок без работ: ответ прежний, уведомлений нет.
        log.lock().unwrap().clear();
        let empty = lesson_of(&state.db, &ivan, tomorrow(13)).await;
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/lessons/{empty}/homework/finish"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!({"message": "Вы ничего не прикрепили"}));
        assert!(sent(&log).is_empty());
    }

    #[tokio::test]
    async fn work_comment_notifies_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app = testing::app_with_api("work-comment-notify", send_stub(log.clone()).await).await;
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
        let id = lesson_of(&state.db, &ivan, tomorrow(11)).await;
        state
            .db
            .add_work(
                id,
                ivan.id,
                MaterialKind::Text,
                None,
                Some("Решение"),
                now_utc(config),
            )
            .await
            .unwrap();
        let wid = state.db.works(id).await.unwrap()[0].id;
        let uri = format!("/api/works/{wid}/comment");

        // Непустой комментарий: сообщение только Telegram-родителю, текст после обрезки.
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"comment": "  Молодец  "})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            sent(&log),
            vec![(55, "💬 Иван: комментарий к работе\nМолодец".to_string())]
        );

        // Стирание пустым и null: без уведомлений.
        log.lock().unwrap().clear();
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"comment": "   "})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(sent(&log).is_empty());
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"comment": null})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(sent(&log).is_empty());

        // Замена текста: снова уведомление.
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"comment": "Хорошо"})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            sent(&log),
            vec![(55, "💬 Иван: комментарий к работе\nХорошо".to_string())]
        );
    }
}
