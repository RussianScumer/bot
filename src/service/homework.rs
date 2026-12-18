//! Домашнее задание и сдача работ: проверки, запись в базу и уведомления.
//! Экранов здесь нет.

use super::lessons::{Reply, draft_expires};
use super::now_utc;
use super::{Refusal, kind_from_mime, upload_filename};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{DraftKind, LessonDetails, LessonStatus, Material, MaterialKind, Student};
use crate::{notify, storage, text};
use anyhow::Result;
use chrono::{DateTime, NaiveDateTime, TimeZone, Utc};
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

/// Начинает черновик задания на доске: следующие сообщения репетитора пойдут к этому уроку.
pub async fn start_board_homework(
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Result<LessonDetails, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if !db.can_manage_lesson(lesson_id).await? {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Board,
        draft_expires(config),
    )
    .await?;
    Ok(Ok(lesson))
}

/// Общие проверки описания задания на доске: урок существует и доступен кабинету,
/// не отменён, описание не пустое. Возвращает обрезанный текст.
async fn board_homework_text<'a>(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    text: &'a str,
) -> Result<Result<&'a str, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if !db.can_manage_lesson(lesson_id).await? {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    let text = text.trim();
    if text.is_empty() {
        return Ok(Err(Refusal::Invalid(
            "Опишите задание: что сделать на доске".to_string(),
        )));
    }
    Ok(Ok(text))
}

/// Добавляет задание на доске: описание обязательно, черновик не трогается и
/// уведомления нет — его отправляет маршрут браузера.
pub async fn add_board_homework(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    text: &str,
) -> Result<Result<(), Refusal>> {
    let text = match board_homework_text(config, db, lesson_id, text).await? {
        Ok(text) => text,
        Err(refusal) => return Ok(Err(refusal)),
    };
    db.add_homework(
        lesson_id,
        MaterialKind::Board,
        None,
        Some(text),
        now_utc(config),
    )
    .await?;
    Ok(Ok(()))
}

/// Добавляет задание на доске по открытому черновику бота: проверки те же, но
/// закрытие черновика и вставка задания идут одной транзакцией. `false` — черновик
/// уже закрыт, просрочен или принадлежит другому уроку/виду; ничего не записано.
pub async fn add_board_homework_from_draft(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    text: &str,
) -> Result<Result<bool, Refusal>> {
    let text = match board_homework_text(config, db, lesson_id, text).await? {
        Ok(text) => text,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let added = db
        .add_homework_from_draft(
            config.id,
            lesson_id,
            DraftKind::Board,
            text,
            now_utc(config),
        )
        .await?;
    Ok(Ok(added))
}

/// Загрузка файла задания из браузера: живой черновик задания этого урока,
/// разрешённый тип и размер, запись на диск и в базу. Возвращает id строки.
pub async fn add_homework_file(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    filename: &str,
    mime: &str,
    stored: &mut storage::Stored,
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
    let id = db
        .add_homework_file(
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
        if notify::send_materials(bot, config, user_id, lesson_id, &homework).await {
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
    let mut rows = vec![vec![InlineKeyboardButton::callback(
        "📝 ДЗ",
        Action::ShowHomework { lesson_id }.to_string(),
    )]];
    // Задание на доске: ссылка на неё той же кнопкой, что в карточке урока.
    if db.board_homework_count(lesson_id).await? > 0
        && let Some(url) = lesson.board_url.as_deref()
        && let Some(url) = super::people::parse_link(url)
    {
        rows.push(vec![InlineKeyboardButton::url("🖼 Доска", url)]);
    }
    let keyboard = InlineKeyboardMarkup::new(rows);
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

/// Срок сдачи ДЗ урока: `due` — местное время репетитора, `None` убирает срок.
/// Прошедший срок и отменённый урок — отказ; задание может быть ещё не прикреплено.
/// Смена или снятие срока стирает отметки напоминаний и просрочки (это делает база).
pub async fn set_due(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    due: Option<NaiveDateTime>,
) -> Result<Result<(), Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = homework_locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
    }
    let behavior = config.behavior();
    let utc = match due {
        None => None,
        Some(due) => {
            if due <= behavior.now().naive_local() {
                return Ok(Err(Refusal::Invalid("Срок уже прошёл".to_string())));
            }
            // Местное время в UTC; earliest — как в service::to_utc и parent::window.
            let Some(at) = behavior.timezone.from_local_datetime(&due).earliest() else {
                return Ok(Err(Refusal::Invalid(
                    "Такого времени нет из-за перевода часов".to_string(),
                )));
            };
            Some(at.with_timezone(&Utc))
        }
    };
    if !db.set_homework_due(lesson_id, utc).await? {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    Ok(Ok(()))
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
    stored: &mut storage::Stored,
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
    let id = db
        .add_work_file(
            lesson_id,
            student.id,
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

/// Конец сдачи: стирает черновик; если работы у ученика есть — записывает факт сдачи
/// и уведомляет репетитора одним сообщением с кнопкой карточки урока, а родителей
/// ученика — тем же текстом с emoji, без кнопки. Сдача после срока помечается в тексте.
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
    let now = now_utc(config);
    // Первое «Готово» фиксирует сдачу и уведомляет один раз; повторное нажатие
    // (в том числе из старого сообщения с кнопкой) ничего не меняет и не шлёт
    // репетитору ещё одно сообщение о сдаче.
    if !db.mark_work_submitted_once(lesson_id, student.id, now).await? {
        let Some(lesson) = db.lesson(lesson_id).await? else {
            return Ok(Err(Refusal::NotFound("Урок не найден")));
        };
        if let Some(reason) = homework_locked(config, &lesson) {
            return Ok(Err(Refusal::Locked(reason)));
        }
        return Ok(Ok(Reply {
            message: "Работы уже отправлены репетитору",
            delivered: true,
        }));
    }
    let delivered = notify_submission(bot, config, db, student, &lesson, now, false).await?;
    Ok(Ok(Reply {
        message: "Работы отправлены репетитору",
        delivered,
    }))
}

/// Уведомление о сдаче ДЗ: репетитору — текст с кнопкой карточки урока, родителям —
/// тот же текст с emoji, без кнопки. `on_board` меняет только «сдал ДЗ на доске».
/// Сдача после срока помечается. Возвращает доставку репетитору.
async fn notify_submission(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson: &LessonDetails,
    now: DateTime<Utc>,
    on_board: bool,
) -> Result<bool> {
    let moment = text::moment(config.local(lesson.starts_at));
    let board = if on_board { " на доске" } else { "" };
    let mut text = if lesson.group_id.is_some() {
        format!(
            "{} ({}) сдал ДЗ{board} к уроку {moment}",
            student.name, lesson.title
        )
    } else {
        format!("{} сдал ДЗ{board} к уроку {moment}", student.name)
    };
    // Сдача после срока: отметка в тексте репетитору и родителям.
    if lesson.homework_due.is_some_and(|due| now > due) {
        text.push_str(" ⚠️ после срока");
    }
    // Та же кнопка, что у бота (keyboards::button); она часть уведомления.
    let keyboard = InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback(
        "Открыть урок",
        Action::OpenLesson {
            lesson_id: lesson.id,
        }
        .to_string(),
    )]]);
    // Родителям — тот же текст с emoji, без кнопки; недошедшее только логируется.
    let parent_text = format!("📝 {text}");
    let delivered = notify::send_with(bot, config.id, text, keyboard).await;
    notify::send_all(bot, &db.parents_of_student(student.id).await?, &parent_text).await;
    Ok(delivered)
}

/// Ученик отмечает сдачу задания на доске: проверки урока, получателя и задания
/// и одна вставка факта сдачи — одним запросом, без перезаписи. Повтор возвращает
/// «Уже отмечено» и ничего не отправляет. Черновик не трогается: открытая сдача
/// файлов может принадлежать другому экрану.
pub async fn submit_on_board(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Result<Reply, Refusal>> {
    let now = now_utc(config);
    // Чужой или несуществующий урок отвечает «не найден» до записи:
    // `mark_submitted_once` для урока вне кабинета возвращает ошибку, а не `false`.
    // Сама вставка по-прежнему проверяет статус, задание, получателя и повтор.
    if db.lesson(lesson_id).await?.is_none()
        || !db
            .lesson_recipients(lesson_id)
            .await?
            .contains(&student.user_id)
    {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    }
    // Единственная авторитетная проверка: урок не отменён, задание на доске есть,
    // ученик — получатель урока, сдачи ещё нет. Уведомляем только после вставки.
    if db.mark_submitted_once(lesson_id, student.id, now).await? {
        let Some(lesson) = db.lesson(lesson_id).await? else {
            return Ok(Err(Refusal::NotFound("Урок не найден")));
        };
        let delivered = notify_submission(bot, config, db, student, &lesson, now, true).await?;
        return Ok(Ok(Reply {
            message: "Отмечено: ДЗ сдано",
            delivered,
        }));
    }
    // Вставка не прошла: та же причина отказа, что была до записи.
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
    if db.board_homework_count(lesson_id).await? == 0 {
        return Ok(Err(Refusal::Invalid(
            "Задание на доске не задано".to_string(),
        )));
    }
    Ok(Ok(Reply {
        message: "Уже отмечено",
        delivered: true,
    }))
}

/// Удаляет работы одного ученика у урока вместе с файлами на диске и факт сдачи:
/// ученик сдаёт заново. Возвращает, сколько работ удалено.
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
    // Ученик сдаёт заново: факт сдачи убирается вместе с работами.
    db.clear_submission(lesson_id, student.id).await?;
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
        notify::send_materials(bot, config, user_id, lesson_id, &works).await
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
            delivered &= notify::send_materials(bot, config, user_id, lesson_id, &materials).await;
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

/// Сдача ДЗ одним учеником для экранов и API: время местное, `late` — сдал после срока.
#[derive(Debug, Clone, serde::Serialize)]
pub struct StudentStatus {
    pub student_id: i64,
    pub name: String,
    pub submitted_at: Option<NaiveDateTime>,
    pub late: bool,
}

/// Статус сдачи ДЗ урока: срок местный, счётчики и список активных получателей.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HomeworkStatus {
    pub due: Option<NaiveDateTime>,
    pub submitted: usize,
    pub total: usize,
    pub students: Vec<StudentStatus>,
}

/// Урок с ДЗ для обзора репетитора: времена местные, счётчики сдачи.
#[derive(Debug, Clone, serde::Serialize)]
pub struct HomeworkOverviewItem {
    pub lesson_id: i64,
    pub title: String,
    pub start: NaiveDateTime,
    pub due: Option<NaiveDateTime>,
    pub submitted: usize,
    pub total: usize,
}

/// Сколько уроков показывает обзор ДЗ (`/homework` и веб-страница).
pub const OVERVIEW_LIMIT: u32 = 30;

/// Кто сдал ДЗ урока: `None`, если урока нет. Отменённый урок статус тоже показывает.
/// Времена — в местном поясе репетитора; `late` сравнивается в UTC (строго после срока).
pub async fn status(config: &Config, db: &Db, lesson_id: i64) -> Result<Option<HomeworkStatus>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(None);
    };
    let students: Vec<StudentStatus> = db
        .homework_status(lesson_id)
        .await?
        .into_iter()
        .map(|row| StudentStatus {
            student_id: row.student_id,
            name: row.name,
            submitted_at: row.submitted_at.map(|at| config.local(at)),
            late: matches!(
                (row.submitted_at, lesson.homework_due),
                (Some(at), Some(due)) if at > due
            ),
        })
        .collect();
    let total = students.len();
    let submitted = students.iter().filter(|s| s.submitted_at.is_some()).count();
    Ok(Some(HomeworkStatus {
        due: lesson.homework_due.map(|d| config.local(d)),
        submitted,
        total,
        students,
    }))
}

/// Обзор ДЗ репетитора: неотменённые уроки с заданием, по сроку (без срока — в конце),
/// не больше `OVERVIEW_LIMIT`. Времена местные; счётчики — по активным получателям.
pub async fn overview(config: &Config, db: &Db) -> Result<Vec<HomeworkOverviewItem>> {
    let lessons = db.homework_lessons(OVERVIEW_LIMIT).await?;
    let mut items = Vec::with_capacity(lessons.len());
    for lesson in lessons {
        let rows = db.homework_status(lesson.lesson_id).await?;
        let total = rows.len();
        let submitted = rows.iter().filter(|r| r.submitted_at.is_some()).count();
        items.push(HomeworkOverviewItem {
            lesson_id: lesson.lesson_id,
            title: lesson.title,
            start: config.local(lesson.starts_at),
            due: lesson.due.map(|d| config.local(d)),
            submitted,
            total,
        });
    }
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{MaterialKind, User, Who};
    use crate::schedule::Interval;
    use crate::service::lessons::cancel;
    use crate::service::{booking, now_utc};
    use crate::web::testing;
    use axum::http::{Method, StatusCode};
    use chrono::{NaiveDateTime, TimeDelta};
    use serde_json::json;
    use std::sync::{Arc, Mutex, RwLock};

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
        let app =
            testing::app_with_api("submission-notify", testing::send_stub(log.clone()).await).await;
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
            testing::sent(&log),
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
        assert!(testing::sent(&log).is_empty());
    }

    #[tokio::test]
    async fn work_comment_notifies_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("work-comment-notify", testing::send_stub(log.clone()).await)
                .await;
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
            testing::sent(&log),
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
        assert!(testing::sent(&log).is_empty());
        let (status, _) = testing::call(
            &app.router,
            Method::POST,
            &uri,
            Some(testing::TUTOR_ID),
            Some(json!({"comment": null})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(testing::sent(&log).is_empty());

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
            testing::sent(&log),
            vec![(55, "💬 Иван: комментарий к работе\nХорошо".to_string())]
        );
    }

    #[tokio::test]
    async fn set_due_checks_and_stores() {
        let (db, path) = open("set-due").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Несуществующий урок — отказ.
        let missing = set_due(&config, &db, id + 100, Some(tomorrow(18)))
            .await
            .unwrap();
        assert_eq!(missing.err(), Some(Refusal::NotFound("Урок не найден")));

        // Прошедший срок: отказ, в базе ничего не записано.
        let past = config.now().naive_local() - TimeDelta::hours(1);
        let refused = set_due(&config, &db, id, Some(past)).await.unwrap();
        assert_eq!(
            refused.unwrap_err(),
            Refusal::Invalid("Срок уже прошёл".to_string())
        );
        assert_eq!(db.lesson(id).await.unwrap().unwrap().homework_due, None);

        // Будущий срок принимается и без прикреплённого задания (config в UTC).
        let due = tomorrow(18);
        set_due(&config, &db, id, Some(due)).await.unwrap().unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(due.and_utc())
        );

        // Смена срока.
        let due2 = tomorrow(20);
        set_due(&config, &db, id, Some(due2))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(due2.and_utc())
        );

        // Снятие срока.
        set_due(&config, &db, id, None).await.unwrap().unwrap();
        assert_eq!(db.lesson(id).await.unwrap().unwrap().homework_due, None);

        // Отменённый урок — отказ.
        cancel(&bot, &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let cancelled = set_due(&config, &db, id, Some(tomorrow(18)))
            .await
            .unwrap();
        assert_eq!(cancelled.err(), Some(Refusal::Locked("Урок отменён")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn set_due_moscow_local() {
        let (db, path) = open("set-due-moscow").await;
        let config = config().with_behavior(|b| b.timezone = chrono_tz::Europe::Moscow);
        // Урок создаётся обычным UTC-хелпером; пояс важен только для set_due.
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Москва круглый год UTC+3: местный срок в базе на 3 часа раньше.
        let due = tomorrow(18);
        set_due(&config, &db, id, Some(due)).await.unwrap().unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(due.and_utc() - TimeDelta::hours(3))
        );

        // Обратно в местное время — тот же срок.
        assert_eq!(
            status(&config, &db, id).await.unwrap().unwrap().due,
            Some(due)
        );
        assert_eq!(
            config.local(db.lesson(id).await.unwrap().unwrap().homework_due.unwrap()),
            due
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submission_marks_and_late_marker() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("submission-late", testing::send_stub(log.clone()).await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let olga = testing::parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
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

        // Без срока: факт сдачи записан, отметки в тексте нет.
        finish_submission(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let submitted = state.db.submission(id, ivan.id).await.unwrap().unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![
                (testing::TUTOR_ID, format!("Иван сдал ДЗ к уроку {moment}")),
                (55, format!("📝 Иван сдал ДЗ к уроку {moment}")),
            ]
        );

        // Повторное «Готово» не шлёт репетитору и родителям второе сообщение
        // и не перезаписывает время сдачи.
        log.lock().unwrap().clear();
        let repeat = finish_submission(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            repeat,
            Reply {
                message: "Работы уже отправлены репетитору",
                delivered: true,
            }
        );
        assert!(testing::sent(&log).is_empty());
        assert_eq!(
            state.db.submission(id, ivan.id).await.unwrap(),
            Some(submitted)
        );

        // После срока: отметка и репетитору, и родителям.
        log.lock().unwrap().clear();
        state.db.clear_submission(id, ivan.id).await.unwrap();
        state
            .db
            .set_homework_due(id, Some(now_utc(config) - TimeDelta::hours(1)))
            .await
            .unwrap();
        finish_submission(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![
                (
                    testing::TUTOR_ID,
                    format!("Иван сдал ДЗ к уроку {moment} ⚠️ после срока")
                ),
                (55, format!("📝 Иван сдал ДЗ к уроку {moment} ⚠️ после срока")),
            ]
        );

        // До срока: отметки нет.
        log.lock().unwrap().clear();
        state.db.clear_submission(id, ivan.id).await.unwrap();
        state
            .db
            .set_homework_due(id, Some(now_utc(config) + TimeDelta::hours(1)))
            .await
            .unwrap();
        finish_submission(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![
                (testing::TUTOR_ID, format!("Иван сдал ДЗ к уроку {moment}")),
                (55, format!("📝 Иван сдал ДЗ к уроку {moment}")),
            ]
        );

        // Пустая сдача: факт сдачи не записывается.
        let empty = lesson_of(&state.db, &ivan, tomorrow(13)).await;
        let reply = finish_submission(&state.bot, config, &state.db, &ivan, empty)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(reply.message, "Вы ничего не прикрепили");
        assert_eq!(state.db.submission(empty, ivan.id).await.unwrap(), None);
    }

    #[tokio::test]
    async fn clear_works_clears_submission() {
        let (db, path) = open("clear-submission").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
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
        finish_submission(&bot, &config, &db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(db.submission(id, ivan.id).await.unwrap().is_some());

        // Работы и факт сдачи убираются вместе.
        let removed = clear_student_works(&config, &db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(removed, 1);
        assert_eq!(db.submission(id, ivan.id).await.unwrap(), None);

        // Повторная очистка: ничего не удалено, факта сдачи по-прежнему нет.
        let removed = clear_student_works(&config, &db, &ivan, id)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(removed, 0);
        assert_eq!(db.submission(id, ivan.id).await.unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn status_counts_and_late() {
        let (db, path) = open("status").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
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

        // Без срока и без сдач: оба ученика в списке по имени, счётчики нулевые.
        let st = status(&config, &db, id).await.unwrap().unwrap();
        assert_eq!(st.due, None);
        assert_eq!(st.total, 2);
        assert_eq!(st.submitted, 0);
        assert_eq!(st.students.len(), 2);
        assert_eq!(st.students[0].name, "Иван");
        assert_eq!(st.students[1].name, "Пётр");
        assert!(st.students.iter().all(|s| s.submitted_at.is_none() && !s.late));

        // Сдача после срока: late у Ивана, у Петра — нет.
        let due = now_utc(&config) - TimeDelta::hours(1);
        db.set_homework_due(id, Some(due)).await.unwrap();
        let at = now_utc(&config);
        db.mark_submitted(id, ivan.id, at).await.unwrap();
        let st = status(&config, &db, id).await.unwrap().unwrap();
        assert_eq!(st.due, Some(config.local(due)));
        assert_eq!(st.submitted, 1);
        assert_eq!(st.total, 2);
        let ivan_row = st.students.iter().find(|s| s.student_id == ivan.id).unwrap();
        assert_eq!(ivan_row.submitted_at, Some(config.local(at)));
        assert!(ivan_row.late);
        let petr_row = st.students.iter().find(|s| s.student_id == petr.id).unwrap();
        assert_eq!(petr_row.submitted_at, None);
        assert!(!petr_row.late);

        // Граница: сдача ровно в срок — не поздно.
        db.mark_submitted(id, petr.id, due).await.unwrap();
        let st = status(&config, &db, id).await.unwrap().unwrap();
        let petr_row = st.students.iter().find(|s| s.student_id == petr.id).unwrap();
        assert!(!petr_row.late);
        assert_eq!(st.submitted, 2);

        // Без срока late всегда false, даже у сдавших.
        db.set_homework_due(id, None).await.unwrap();
        let st = status(&config, &db, id).await.unwrap().unwrap();
        assert!(st.students.iter().all(|s| !s.late));

        // Несуществующий урок — None.
        assert!(status(&config, &db, id + 100).await.unwrap().is_none());

        // Отменённый урок статус тоже показывает.
        cancel(&bot, &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(status(&config, &db, id).await.unwrap().is_some());

        // Пустая группа: получателей нет.
        let eg = db.upsert_group("Пустая").await.unwrap();
        let eid = booking::commit(
            &bot,
            &config,
            &db,
            Who::Group(eg.id),
            tomorrow(12),
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id;
        let st = status(&config, &db, eid).await.unwrap().unwrap();
        assert_eq!(st.total, 0);
        assert_eq!(st.submitted, 0);
        assert!(st.students.is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn status_json_shape() {
        let (db, path) = open("status-json").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Контракт JSON для бота и веб-API: имена полей и формат времён.
        let due = now_utc(&config) + TimeDelta::hours(2);
        db.set_homework_due(id, Some(due)).await.unwrap();
        let at = now_utc(&config);
        db.mark_submitted(id, ivan.id, at).await.unwrap();
        let st = status(&config, &db, id).await.unwrap().unwrap();
        assert_eq!(
            serde_json::to_value(&st).unwrap(),
            json!({
                "due": testing::iso(config.local(due)),
                "submitted": 1,
                "total": 1,
                "students": [
                    {
                        "student_id": ivan.id,
                        "name": "Иван",
                        "submitted_at": testing::iso(config.local(at)),
                        "late": false
                    }
                ]
            })
        );

        // Снятый срок и стёртая сдача — null в JSON.
        db.set_homework_due(id, None).await.unwrap();
        db.clear_submission(id, ivan.id).await.unwrap();
        let value =
            serde_json::to_value(status(&config, &db, id).await.unwrap().unwrap()).unwrap();
        assert_eq!(value["due"], json!(null));
        assert_eq!(value["students"][0]["submitted_at"], json!(null));
        assert_eq!(value["students"][0]["late"], json!(false));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn overview_order_and_counts() {
        let (db, path) = open("overview").await;
        let (config, bot) = (config(), bot());
        let ivan = student(&db, 1, "Иван").await;
        let a = lesson_of(&db, &ivan, tomorrow(10)).await;
        let b = lesson_of(&db, &ivan, tomorrow(12)).await;
        let c = lesson_of(&db, &ivan, tomorrow(14)).await;
        let d = lesson_of(&db, &ivan, tomorrow(16)).await;
        // Пятый урок без задания — в обзор не попадёт.
        lesson_of(&db, &ivan, tomorrow(18)).await;

        for id in [a, b, c, d] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now_utc(&config))
                .await
                .unwrap();
        }
        let now = now_utc(&config);
        db.set_homework_due(a, Some(now + TimeDelta::hours(2)))
            .await
            .unwrap();
        db.set_homework_due(c, Some(now - TimeDelta::hours(2)))
            .await
            .unwrap();
        db.set_homework_due(d, Some(now + TimeDelta::hours(1)))
            .await
            .unwrap();
        // Отменённый урок в обзор не попадает.
        cancel(&bot, &config, &db, d, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        db.mark_submitted(a, ivan.id, now).await.unwrap();

        // Порядок базы: просроченный, ближайший срок, без срока — в конце.
        let items = overview(&config, &db).await.unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(
            items.iter().map(|i| i.lesson_id).collect::<Vec<_>>(),
            vec![c, a, b]
        );
        assert_eq!((items[0].submitted, items[0].total), (0, 1));
        assert_eq!((items[1].submitted, items[1].total), (1, 1));
        assert_eq!(items[2].due, None);
        assert_eq!((items[2].submitted, items[2].total), (0, 1));

        // Времена местные.
        assert_eq!(
            items[1].start,
            config.local(db.lesson(a).await.unwrap().unwrap().starts_at)
        );
        assert_eq!(items[1].due, Some(config.local(now + TimeDelta::hours(2))));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn overview_caps_at_limit() {
        let (db, path) = open("overview-cap").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;

        // 31 свободный часовой слот подряд (~2 суток): все с заданием.
        let base = tomorrow(9).and_utc();
        let intervals: Vec<UtcInterval> = (0..31)
            .map(|i| {
                let s = base + TimeDelta::hours(i);
                UtcInterval::new(s, s + TimeDelta::hours(1))
            })
            .collect();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &intervals)
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        for l in &lessons {
            db.add_homework(l.id, MaterialKind::Text, None, Some("ДЗ"), now_utc(&config))
                .await
                .unwrap();
        }

        // Обзор ограничен OVERVIEW_LIMIT.
        assert_eq!(OVERVIEW_LIMIT, 30);
        let items = overview(&config, &db).await.unwrap();
        assert_eq!(items.len(), 30);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_homework_and_submission() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("board-homework", testing::send_stub(log.clone()).await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = testing::student(&state.db, 42, "Иван").await;
        let olga = testing::parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let id = lesson_of(&state.db, &ivan, tomorrow(11)).await;
        let moment = text::moment(
            config.local(
                state
                    .db
                    .lesson(id)
                    .await
                    .unwrap()
                    .unwrap()
                    .starts_at,
            ),
        );

        // Урока нет — 404; пустое описание — 422.
        let missing = add_board_homework(config, &state.db, id + 100, "Доска")
            .await
            .unwrap();
        assert_eq!(missing.err(), Some(Refusal::NotFound("Урок не найден")));
        let blank = add_board_homework(config, &state.db, id, "   ")
            .await
            .unwrap();
        assert_eq!(
            blank.err(),
            Some(Refusal::Invalid(
                "Опишите задание: что сделать на доске".to_string()
            ))
        );

        // Описание обрезается и хранится обычным заданием на доске.
        add_board_homework(config, &state.db, id, "  Сделать на доске  ")
            .await
            .unwrap()
            .unwrap();
        let board = state.db.homework(id).await.unwrap().pop().unwrap();
        assert_eq!(board.kind, MaterialKind::Board);
        assert_eq!(board.text.as_deref(), Some("Сделать на доске"));

        // Отменённый урок — 409, задание не добавляется.
        let cancelled = lesson_of(&state.db, &ivan, tomorrow(13)).await;
        cancel(&state.bot, config, &state.db, cancelled, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let refused = add_board_homework(config, &state.db, cancelled, "Доска")
            .await
            .unwrap();
        assert_eq!(refused.err(), Some(Refusal::Locked("Урок отменён")));
        assert_eq!(state.db.homework_count(cancelled).await.unwrap(), 0);

        // Урок с одним заданием на доске попадает в обзор, сроки и напоминания.
        let now = now_utc(config);
        state
            .db
            .set_homework_due(id, Some(now + TimeDelta::hours(2)))
            .await
            .unwrap();
        assert!(
            overview(config, &state.db)
                .await
                .unwrap()
                .iter()
                .any(|item| item.lesson_id == id)
        );
        let due_between = state
            .db
            .homework_due_between(now, now + TimeDelta::hours(24), now)
            .await
            .unwrap();
        assert!(due_between.iter().any(|row| row.lesson_id == id));
        let reminders = state.db.homework_reminders_due(now, 3).await.unwrap();
        assert!(
            reminders
                .iter()
                .any(|row| row.lesson_id == id && row.student_id == ivan.id)
        );

        // Чужой урок для ученика — 404; урок без задания на доске — 422.
        let other = testing::student(&state.db, 43, "Пётр").await;
        let foreign = submit_on_board(&state.bot, config, &state.db, &other, id)
            .await
            .unwrap();
        assert_eq!(foreign.err(), Some(Refusal::NotFound("Урок не найден")));
        let plain = lesson_of(&state.db, &ivan, tomorrow(15)).await;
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
        let no_board = submit_on_board(&state.bot, config, &state.db, &ivan, plain)
            .await
            .unwrap();
        assert_eq!(
            no_board.err(),
            Some(Refusal::Invalid("Задание на доске не задано".to_string()))
        );
        assert_eq!(state.db.submission(plain, ivan.id).await.unwrap(), None);

        // Сдача файлом уже была: доска не перезаписывает время и молчит.
        // Отменённый урок выше уже разослал уведомления — очищаем журнал.
        log.lock().unwrap().clear();
        let earlier = now_utc(config) - TimeDelta::hours(1);
        state.db.mark_submitted(id, ivan.id, earlier).await.unwrap();
        let repeat = submit_on_board(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repeat.message, "Уже отмечено");
        assert!(testing::sent(&log).is_empty());
        assert_eq!(state.db.submission(id, ivan.id).await.unwrap(), Some(earlier));
        // После сдачи урок уходит из напоминаний.
        let reminders = state.db.homework_reminders_due(now, 3).await.unwrap();
        assert!(!reminders.iter().any(|row| row.lesson_id == id));

        // Черновик сдачи не закрывается: первая сдача на доске уведомляет и оставляет его.
        state.db.clear_submission(id, ivan.id).await.unwrap();
        start_submission(config, &state.db, &ivan, id)
            .await
            .unwrap()
            .unwrap();
        state
            .db
            .set_homework_due(id, Some(now_utc(config) - TimeDelta::hours(1)))
            .await
            .unwrap();
        let reply = submit_on_board(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.message, "Отмечено: ДЗ сдано");
        assert_eq!(
            testing::sent(&log),
            vec![
                (
                    testing::TUTOR_ID,
                    format!("Иван сдал ДЗ на доске к уроку {moment} ⚠️ после срока")
                ),
                (55, format!("📝 Иван сдал ДЗ на доске к уроку {moment} ⚠️ после срока")),
            ]
        );
        assert_eq!(
            state
                .db
                .draft(ivan.user_id, now_utc(config))
                .await
                .unwrap(),
            Some((id, DraftKind::Submission))
        );
        let first = state.db.submission(id, ivan.id).await.unwrap().unwrap();

        // Повтор молчит и время не меняет.
        log.lock().unwrap().clear();
        let repeat = submit_on_board(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(repeat.message, "Уже отмечено");
        assert!(testing::sent(&log).is_empty());
        assert_eq!(state.db.submission(id, ivan.id).await.unwrap(), Some(first));

        // Отменённый урок — 409, сдача остаётся прежней.
        cancel(&state.bot, config, &state.db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let cancelled_submit = submit_on_board(&state.bot, config, &state.db, &ivan, id)
            .await
            .unwrap();
        assert_eq!(cancelled_submit.err(), Some(Refusal::Locked("Урок отменён")));
        assert_eq!(state.db.submission(id, ivan.id).await.unwrap(), Some(first));
    }

    #[tokio::test]
    async fn board_homework_respects_tutor_scope() {
        let (db, path) = open("board-scope").await;
        let config = config();
        let ivan = student(&db, 2, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.bootstrap_owner(config.id).await.unwrap();

        // Свой кабинет и строка без владельца (единственный активный) доступны.
        let own = db.scoped(config.id);
        start_board_homework(&config, &own, id).await.unwrap().unwrap();
        add_board_homework(&config, &own, id, "Сделать на доске")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.board_homework_count(id).await.unwrap(), 1);

        // Чужой кабинет видит урок как несуществующий и ничего не пишет.
        let foreign = db.scoped(99);
        assert_eq!(
            start_board_homework(&config, &foreign, id)
                .await
                .unwrap()
                .err(),
            Some(Refusal::NotFound("Урок не найден"))
        );
        assert_eq!(
            add_board_homework(&config, &foreign, id, "Доска")
                .await
                .unwrap()
                .err(),
            Some(Refusal::NotFound("Урок не найден"))
        );
        assert_eq!(db.board_homework_count(id).await.unwrap(), 1);

        let _ = std::fs::remove_file(&path);
    }
}
