//! Домашнее задание к уроку и сдача работ учеником.
//!
//! Репетитор нажимает «📝 ДЗ» у урока, и всё, что он пришлёт боту до «Готово»,
//! становится заданием этого урока. Ученик получает задание по кнопке и сдаёт
//! работу: его сообщения с живым черновиком сдачи сохраняются как работы к уроку.
//! В отличие от материалов, ДЗ доступно и у прошедшего урока: блокирует только отмена.

use super::flow::{DAYS_AHEAD, Screen};
use super::keyboards::{button, menu, none};
use super::lessons::{back_to_lesson, lesson_gone, lesson_screen};
use super::materials::{material_of, web_upload_notice};
use super::stream;
use crate::callback::Action;
use crate::config::Config;
use crate::db::{AttachmentTarget, Db};
use crate::models::{DraftKind, LessonDetails, LessonStatus, Student};
use crate::service::{Refusal, homework, lessons, now_utc};
use crate::text;
use anyhow::Result;
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};
use teloxide::{prelude::*, types::InlineKeyboardMarkup};

/// Экран прикрепления задания: следующие сообщения репетитора пойдут к этому уроку.
pub async fn attach_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    notice: Option<&str>,
) -> Result<Screen> {
    let lesson = match homework::start_homework(config, db, lesson_id).await? {
        Ok(lesson) => lesson,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let count = db.homework_count(lesson_id).await?;

    let mut lines = Vec::new();
    if let Some(notice) = notice {
        lines.push(notice.to_string());
    }
    lines.push(format!(
        "📝 ДЗ к уроку: {}, {}",
        lesson.title,
        text::moment(config.local(lesson.starts_at))
    ));
    lines.push(
        "Пришлите текст или файлы: документы, фото, видео, аудио, голосовые. \
         Ученик получит задание сразу, ещё оно доступно по кнопке «📝 ДЗ»."
            .to_string(),
    );
    lines.push(format!("Прикреплено: {count}"));
    Ok(Screen::new(lines.join("\n"), keyboard(lesson_id, count)))
}

/// Экран задания на доске: следующие сообщения репетитора станут его описанием.
pub async fn board_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    notice: Option<&str>,
) -> Result<Screen> {
    let lesson = match homework::start_board_homework(config, db, lesson_id).await? {
        Ok(lesson) => lesson,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let count = db.board_homework_count(lesson_id).await?;

    let mut lines = Vec::new();
    if let Some(notice) = notice {
        lines.push(notice.to_string());
    }
    lines.push(format!(
        "📋 ДЗ на доске: {}, {}",
        lesson.title,
        text::moment(config.local(lesson.starts_at))
    ));
    lines.push("Пришлите описание задания: что сделать на доске. Описание обязательно.".to_string());
    if count > 0 {
        lines.push(format!("На доске: {count}"));
    }
    let keyboard = InlineKeyboardMarkup::new([vec![button(
        "« К уроку",
        Action::CancelBoardHomework { lesson_id },
    )]]);
    Ok(Screen::new(lines.join("\n"), keyboard))
}

/// «К уроку» из экрана описания на доске: закрывает только черновик доски этого
/// урока, чужой или устаревший не трогает. Карточку чужого урока не открывает.
pub(super) async fn leave_board_prompt(
    config: &Config,
    db: &Db,
    lesson_id: i64,
) -> Result<Screen> {
    db.end_draft_if(config.id, lesson_id, DraftKind::Board, now_utc(config))
        .await?;
    if !db.can_manage_lesson(lesson_id).await? {
        return Ok(lesson_gone());
    }
    lesson_screen(config, db, lesson_id).await
}

/// Сохраняет одно описание задания на доске из живого черновика `Board`: задание и
/// закрытие черновика идут одной транзакцией, ученики получают уведомление сразу.
/// Не текст или пустое сообщение — повторный экран с подсказкой; черновик живёт дальше.
pub(super) async fn attach_board(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    msg: &Message,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(config.id).await?;
        return Ok(lesson_gone());
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        db.end_draft(config.id).await?;
        return Ok(back_to_lesson(
            &format!("{reason}, задание не сохранено"),
            lesson_id,
        ));
    }
    let description = msg.text().map(str::trim).unwrap_or_default();
    if description.is_empty() {
        return board_screen(
            config,
            db,
            lesson_id,
            Some("Нужно описание: пришлите текстом, что сделать на доске"),
        )
        .await;
    }
    match homework::add_board_homework_from_draft(config, db, lesson_id, description).await? {
        Ok(true) => {}
        // Черновик уже закрыт или принадлежит другому запросу: второе задание
        // не появляется и уведомление не уходит.
        Ok(false) => return lesson_screen(config, db, lesson_id).await,
        Err(refusal) => {
            return Ok(match refusal {
                Refusal::NotFound(_) => {
                    db.end_draft(config.id).await?;
                    lesson_gone()
                }
                Refusal::Locked(reason) => {
                    db.end_draft(config.id).await?;
                    back_to_lesson(&format!("{reason}, задание не сохранено"), lesson_id)
                }
                refusal => back_to_lesson(&refusal.text(), lesson_id),
            });
        }
    }
    // Недошедшее уведомление уже залогировано; результат доставки не показываем.
    homework::assign_notice(bot, config, db, lesson_id).await?;
    let count = db.board_homework_count(lesson_id).await?;
    Ok(back_to_lesson(
        &format!(
            "📋 Добавлено к уроку {}, {}. На доске: {count}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        lesson_id,
    ))
}

/// «Готово» репетитора: черновик заканчивается, ученики получают задание,
/// показывается карточка урока.
pub async fn done(bot: &Bot, config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    db.end_draft(config.id).await?;
    if db.homework_count(lesson_id).await? > 0 {
        // Недошедшее уведомление уже залогировано; результат доставки не показываем.
        homework::assign_notice(bot, config, db, lesson_id).await?;
    }
    lesson_screen(config, db, lesson_id).await
}

/// Удаляет задание неотменённого урока (прошедший — можно) вместе с файлами на диске,
/// снова экран прикрепления.
pub async fn clear(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let removed = match homework::clear_homework(config, db, lesson_id).await? {
        Ok(removed) => removed,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let notice = text::count(removed as usize, ["задание", "задания", "заданий"]);
    attach_screen(config, db, lesson_id, Some(&format!("Удалено: {notice}"))).await
}

/// Выбор дня срока ДЗ: ближайшие DAYS_AHEAD дней без фильтра свободного времени —
/// срок не урок, ему подойдёт любой день. Задание может быть ещё не прикреплено.
pub async fn due_days_screen(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        return Ok(back_to_lesson(reason, lesson_id));
    }
    let today = config.now().naive_local().date();
    let buttons: Vec<_> = (0..DAYS_AHEAD)
        .map(|i| today + TimeDelta::days(i as i64))
        .map(|date| button(text::day_button(date), Action::DuePickDay { lesson_id, date }))
        .collect();
    Ok(Screen::new(
        format!(
            "{}, {}: выберите день срока",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        menu(buttons, 3, Some(Action::OpenLesson { lesson_id })),
    ))
}

/// Выбор времени срока: почасовая сетка 00:00–23:00 плюс «23:59» — срок может быть
/// вне рабочего дня. Прошедшие времена не предлагаются; сервис перепроверит при нажатии.
pub async fn due_times_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    date: NaiveDate,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        return Ok(back_to_lesson(reason, lesson_id));
    }
    let now = config.now().naive_local();
    let mut candidates: Vec<NaiveDateTime> = (0..24u32)
        .map(|h| date.and_hms_opt(h, 0, 0).unwrap())
        .collect();
    candidates.push(date.and_hms_opt(23, 59, 0).unwrap());
    let buttons: Vec<_> = candidates
        .into_iter()
        .filter(|start| *start > now)
        .map(|start| button(text::time(start), Action::DuePickTime { lesson_id, start }))
        .collect();
    // «Назад» — к выбору дня: DuePickDay открыл бы это же время снова.
    let back = Some(Action::HomeworkDue { lesson_id });
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!("{}: на {} время уже прошло", lesson.title, text::date(date)),
            back,
        ));
    }
    Ok(Screen::new(
        format!(
            "{}, {}: выберите время срока",
            lesson.title,
            text::day_button(date)
        ),
        menu(buttons, 4, back),
    ))
}

/// Установка или снятие срока ДЗ: сервис проверяет урок и время, карточка перерисовывается.
pub async fn set_due(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    due: Option<NaiveDateTime>,
) -> Result<Screen> {
    Ok(
        match homework::set_due(config, db, lesson_id, due).await? {
            Ok(()) => lesson_screen(config, db, lesson_id).await?,
            Err(Refusal::NotFound(_)) => lesson_gone(),
            Err(refusal) => back_to_lesson(&refusal.text(), lesson_id),
        },
    )
}

/// Присылает задание урока репетитору или ученику урока (`student`).
/// Возвращает подсказку для нажавшего.
pub async fn show(
    bot: &Bot,
    config: &Config,
    db: &Db,
    user_id: i64,
    student: Option<&Student>,
    lesson_id: i64,
) -> Result<String> {
    Ok(
        match homework::send_homework(bot, config, db, user_id, student, lesson_id).await? {
            Ok(reply) => reply.message.to_string(),
            Err(refusal) => refusal.text(),
        },
    )
}

/// Присылает работы: репетитору все, ученику только его.
/// Возвращает подсказку для нажавшего.
pub async fn show_works(
    bot: &Bot,
    config: &Config,
    db: &Db,
    user_id: i64,
    student: Option<&Student>,
    lesson_id: i64,
) -> Result<String> {
    Ok(
        match homework::send_works(bot, config, db, user_id, student, lesson_id).await? {
            Ok(reply) => reply.message.to_string(),
            Err(refusal) => refusal.text(),
        },
    )
}

/// Меню ученика после просмотра задания: сдать работу и посмотреть свои.
pub async fn student_menu(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    // Чужой урок для ученика выглядит как несуществующий.
    if !db
        .lesson_recipients(lesson_id)
        .await?
        .contains(&student.user_id)
    {
        return Ok(lesson_gone());
    }
    if db.homework_count(lesson_id).await? == 0 {
        return Ok(Screen::new("Задания нет", none()));
    }
    let mut lines = vec![format!(
        "📝 ДЗ к уроку: {}, {}",
        lesson.title,
        text::moment(config.local(lesson.starts_at))
    )];
    let submitted = db.submission(lesson_id, student.id).await?;
    lines.extend(due_lines(config, &lesson, submitted));
    lines.push("Ваши уроки: /my".to_string());
    let has_board = db.board_homework_count(lesson_id).await? > 0;
    let mut rows = Vec::new();
    if lesson.status != LessonStatus::Cancelled {
        rows.push(vec![button(
            "Сдать работу",
            Action::BeginSubmission { lesson_id },
        )]);
    }
    if has_board
        && let Some(url) = lesson.board_url.as_deref()
        && let Some(button) = stream::join_button(url, "🖼 Открыть доску")
    {
        rows.push(vec![button]);
    }
    if has_board && lesson.status != LessonStatus::Cancelled && submitted.is_none() {
        rows.push(vec![button(
            "✅ Сдал на доске",
            Action::BoardSubmitted { lesson_id },
        )]);
    }
    if db.student_work_count(lesson_id, student.id).await? > 0 {
        rows.push(vec![button("Домашнее задание", Action::ShowWorks { lesson_id })]);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// Экран сдачи: следующие сообщения ученика станут его работами к уроку.
pub async fn submit_screen(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Screen> {
    let lesson = match homework::start_submission(config, db, student, lesson_id).await? {
        Ok(lesson) => lesson,
        // «К уроку» ученику не подходит: OpenLesson — кнопка репетитора.
        Err(refusal) => return Ok(Screen::new(refusal.text(), none())),
    };
    let count = db.student_work_count(lesson_id, student.id).await?;
    let mut lines = vec![format!(
        "📝 Сдача ДЗ к уроку: {}, {}",
        lesson.title,
        text::moment(config.local(lesson.starts_at))
    )];
    lines.extend(due_lines(
        config,
        &lesson,
        db.submission(lesson_id, student.id).await?,
    ));
    lines.push(
        "Пришлите файлы или текст работы: документы, фото, видео, аудио, голосовые. \
         Когда закончите, нажмите «Готово»."
            .to_string(),
    );
    lines.push(format!("Прикреплено: {count}"));
    Ok(Screen::new(lines.join("\n"), submit_keyboard(lesson_id)))
}

/// «Готово» ученика: черновик заканчивается, репетитор получает уведомление.
pub async fn submit_done(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Screen> {
    Ok(
        match homework::finish_submission(bot, config, db, student, lesson_id).await? {
            Ok(reply) => Screen::new(reply.message, none()),
            Err(refusal) => Screen::new(refusal.text(), none()),
        },
    )
}

/// Обзор сдачи ДЗ для репетитора (/homework): строка на урок и кнопка карточки.
/// Порядок, лимит и местные времена — из сервиса: по сроку, без срока в конце,
/// не больше OVERVIEW_LIMIT; отменённые уроки и уроки без задания уже отсеяны.
pub async fn overview_screen(config: &Config, db: &Db) -> Result<Screen> {
    let items = homework::overview(config, db).await?;
    if items.is_empty() {
        return Ok(Screen::new(
            "📝 ДЗ пока нет: прикрепите задание кнопкой «📝 ДЗ» у урока",
            none(),
        ));
    }
    let mut lines = vec!["📝 ДЗ: кто сдал, кто нет".to_string()];
    let mut rows = Vec::new();
    for item in &items {
        let start = text::short_moment(item.start);
        let due = match item.due {
            Some(due) => text::short_moment(due),
            None => "без срока".to_string(),
        };
        lines.push(format!(
            "{} — {} — ⏰ {} — Сдали: {} из {}",
            item.title, start, due, item.submitted, item.total
        ));
        rows.push(vec![button(
            format!("{start} {}", item.title),
            Action::OpenLesson {
                lesson_id: item.lesson_id,
            },
        )]);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// Сохраняет сообщение репетитора как задание урока из черновика.
/// Вызывается из `materials::attach`, пока жив черновик `Homework`.
pub(super) async fn attach(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    msg: &Message,
) -> Result<Option<Screen>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(config.id).await?;
        return Ok(Some(lesson_gone()));
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        db.end_draft(config.id).await?;
        return Ok(Some(back_to_lesson(
            &format!("{reason}, задание не сохранено"),
            lesson_id,
        )));
    }
    let Some(attachment) = material_of(msg) else {
        return Ok(Some(Screen::new(
            "Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, \
             аудио или голосовое",
            keyboard(lesson_id, db.homework_count(lesson_id).await?),
        )));
    };
    let notice = web_upload_notice(config, lesson_id, true, &attachment);
    let count = db
        .add_incoming_attachment(
            AttachmentTarget::Homework,
            lesson_id,
            attachment,
            now_utc(config),
        )
        .await?;
    // Пока репетитор присылает задание, черновик не истекает.
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Homework,
        lessons::draft_expires(config),
    )
    .await?;
    Ok(Some(Screen::new(
        format!(
            "📝 Добавлено к уроку {}, {}. Всего: {count}{notice}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        keyboard(lesson_id, count),
    )))
}

/// Сохраняет сообщение ученика как его работу к уроку из черновика сдачи.
/// `None` — черновика сдачи нет, отвечать не нужно.
pub(super) async fn attach_submission(
    config: &Config,
    db: &Db,
    student: &Student,
    msg: &Message,
) -> Result<Option<Screen>> {
    let Some((lesson_id, kind)) = db.draft(student.user_id, now_utc(config)).await? else {
        return Ok(None);
    };
    if kind != DraftKind::Submission {
        return Ok(None);
    }
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(student.user_id).await?;
        return Ok(Some(lesson_gone()));
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        db.end_draft(student.user_id).await?;
        return Ok(Some(Screen::new(
            format!("{reason}, работа не сохранена"),
            none(),
        )));
    }
    let Some(attachment) = material_of(msg) else {
        return Ok(Some(Screen::new(
            "Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, \
             аудио или голосовое",
            submit_keyboard(lesson_id),
        )));
    };
    let notice = web_upload_notice(config, lesson_id, false, &attachment);
    let count = db
        .add_incoming_attachment(
            AttachmentTarget::Work(student.id),
            lesson_id,
            attachment,
            now_utc(config),
        )
        .await?;
    // Пока ученик присылает работы, черновик не истекает.
    db.start_draft(
        student.user_id,
        lesson_id,
        DraftKind::Submission,
        lessons::draft_expires(config),
    )
    .await?;
    Ok(Some(Screen::new(
        format!(
            "📥 Добавлено к уроку {}, {}. Всего: {count}{notice}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        submit_keyboard(lesson_id),
    )))
}

fn keyboard(lesson_id: i64, count: i64) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button("Готово", Action::HomeworkDone { lesson_id })]];
    if count > 0 {
        rows.push(vec![
            button("Показать", Action::ShowHomework { lesson_id }),
            button("Очистить", Action::ClearHomework { lesson_id }),
        ]);
    }
    // Срок можно задать и до прикрепления задания.
    rows.push(vec![button("⏰ Срок", Action::HomeworkDue { lesson_id })]);
    InlineKeyboardMarkup::new(rows)
}

fn submit_keyboard(lesson_id: i64) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new([vec![button("Готово", Action::SubmissionDone { lesson_id })]])
}

/// Строки срока и сдачи для ученика: срок (если задан) и факт сдачи по «Готово».
fn due_lines(
    config: &Config,
    lesson: &LessonDetails,
    submitted: Option<DateTime<Utc>>,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(due) = lesson.homework_due {
        lines.push(format!("⏰ Срок: {}", text::moment(config.local(due))));
    }
    lines.push(match submitted {
        Some(at) if lesson.homework_due.is_some_and(|due| at > due) => {
            format!("✅ Сдано {} (поздно)", text::time(config.local(at)))
        }
        Some(at) => format!("✅ Сдано {}", text::time(config.local(at))),
        None => "❌ Не сдано".to_string(),
    });
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::Booking;
    use crate::models::{MaterialKind, User, Who};
    use crate::schedule::Interval;
    use crate::service::booking;
    use crate::service::lessons::cancel;
    use crate::storage;
    use crate::web::testing;
    use chrono::{NaiveDateTime, TimeDelta};
    use teloxide::types::InlineKeyboardButtonKind;
    use std::sync::{Arc, Mutex, RwLock};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-homework-screens-{name}-{}.db",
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

    /// Текстовое сообщение ученика в личном чате.
    fn text_message(user_id: i64, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": user_id, "is_bot": false, "first_name": "Ученик"},
            "chat": {"id": user_id, "type": "private", "first_name": "Ученик"},
            "date": 0,
            "text": text,
        }))
        .unwrap()
    }

    /// Кнопки экрана как пары (текст, callback data).
    fn buttons(screen: &Screen) -> Vec<(String, String)> {
        screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(data) => (b.text.clone(), data.clone()),
                other => panic!("не кнопка с данными: {other:?}"),
            })
            .collect()
    }

    /// Только callback-данные кнопок: в меню ученика рядом бывают и URL-кнопки.
    fn callback_data(screen: &Screen) -> Vec<String> {
        screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(data) => Some(data.clone()),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn attach_screen_starts_draft_and_allows_past() {
        let (db, path) = open("attach-screen").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        let screen = attach_screen(&config, &db, id, None).await.unwrap();
        assert!(screen.text.contains("Прикреплено: 0"));
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Homework))
        );
        assert_eq!(
            buttons(&screen),
            [
                ("Готово".to_string(), format!("hf:{id}")),
                ("⏰ Срок".to_string(), format!("hu:{id}")),
            ]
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
        let screen = attach_screen(&config, &db, lessons[0].id, None)
            .await
            .unwrap();
        assert!(screen.text.contains("Прикреплено: 0"));

        cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = attach_screen(&config, &db, id, None).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_screen_and_student_buttons() {
        let (db, path) = open("board-screen").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let tg = Bot::new("0:test").set_api_url(testing::send_stub(log.clone()).await);

        // Экран: заголовок, обязательное описание и возврат к карточке урока.
        let screen = board_screen(&config, &db, id, None).await.unwrap();
        let lesson = db.lesson(id).await.unwrap().unwrap();
        assert_eq!(
            screen.text,
            format!(
                "📋 ДЗ на доске: Иван, {}\n\
                 Пришлите описание задания: что сделать на доске. Описание обязательно.",
                text::moment(config.local(lesson.starts_at))
            )
        );
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("bc:{id}"))]
        );
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Board))
        );

        // Пустое сообщение оставляет черновик и просит описание.
        let screen = attach_board(&tg, &config, &db, id, &text_message(1, "   "))
            .await
            .unwrap();
        assert!(
            screen
                .text
                .contains("Нужно описание: пришлите текстом, что сделать на доске")
        );
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Board))
        );

        // Валидное описание сохраняется заданием на доске, черновик закрывается,
        // ученики получают уведомление сразу.
        let screen = attach_board(&tg, &config, &db, id, &text_message(1, "Сделать на доске"))
            .await
            .unwrap();
        assert!(screen.text.contains("На доске: 1"));
        let board = db.homework(id).await.unwrap().pop().unwrap();
        assert_eq!(board.kind, MaterialKind::Board);
        assert_eq!(db.board_homework_count(id).await.unwrap(), 1);
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);
        assert_eq!(testing::sent(&log).len(), 1);

        // Меню ученика: ссылка на доску и «Сдал на доске»; после сдачи кнопки сдачи нет.
        let url = "https://board.example/ivan";
        db.set_board_url(Who::Student(ivan.id), Some(url))
            .await
            .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        let urls: Vec<(String, String)> = screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| match &b.kind {
                InlineKeyboardButtonKind::Url(url) => Some((b.text.clone(), url.to_string())),
                _ => None,
            })
            .collect();
        assert_eq!(urls, [("🖼 Открыть доску".to_string(), url.to_string())]);
        assert!(callback_data(&screen).contains(&format!("bs:{id}")));
        db.mark_submitted(id, ivan.id, now_utc(&config))
            .await
            .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(!callback_data(&screen).contains(&format!("bs:{id}")));

        // Старая кнопка «ДЗ на доске» у отменённого урока: карточка и отказ.
        cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = board_screen(&config, &db, id, None).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_save_takes_one_prompt_once() {
        let (db, path) = open("board-save").await;
        let config = config();
        let ivan = student(&db, 2, "Иван").await;
        let petr = student(&db, 3, "Пётр").await;
        let board_lesson = lesson_of(&db, &ivan, tomorrow(11)).await;
        let other_lesson = lesson_of(&db, &petr, tomorrow(12)).await;

        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new("0:test").set_api_url(testing::send_stub(log.clone()).await);

        // Один открытый запрос принимает ровно одно описание: два одновременных
        // сообщения сохраняют одно задание и шлют одно уведомление.
        board_screen(&config, &db, board_lesson, None).await.unwrap();
        let first_msg = text_message(1, "Первое");
        let second_msg = text_message(1, "Второе");
        let (first, second) = tokio::join!(
            attach_board(&bot, &config, &db, board_lesson, &first_msg),
            attach_board(&bot, &config, &db, board_lesson, &second_msg),
        );
        first.unwrap();
        second.unwrap();
        assert_eq!(db.board_homework_count(board_lesson).await.unwrap(), 1);
        assert_eq!(testing::sent(&log).len(), 1);
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);

        // Без нового открытого запроса сообщение ничего не добавляет и молчит.
        attach_board(&bot, &config, &db, board_lesson, &text_message(1, "Третье"))
            .await
            .unwrap();
        assert_eq!(db.board_homework_count(board_lesson).await.unwrap(), 1);
        assert_eq!(testing::sent(&log).len(), 1);

        // Чужой живой черновик не трогается и не уведомляет.
        attach_screen(&config, &db, other_lesson, None).await.unwrap();
        attach_board(&bot, &config, &db, board_lesson, &text_message(1, "Чужой"))
            .await
            .unwrap();
        assert_eq!(db.board_homework_count(board_lesson).await.unwrap(), 1);
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((other_lesson, DraftKind::Homework))
        );
        assert_eq!(testing::sent(&log).len(), 1);

        // Новый запрос добавляет ещё одно задание и шлёт ещё одно уведомление.
        board_screen(&config, &db, board_lesson, None).await.unwrap();
        attach_board(&bot, &config, &db, board_lesson, &text_message(1, "Второе задание"))
            .await
            .unwrap();
        assert_eq!(db.board_homework_count(board_lesson).await.unwrap(), 2);
        assert_eq!(testing::sent(&log).len(), 2);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_back_closes_only_matching_prompt() {
        let (db, path) = open("board-back").await;
        let config = config();
        let ivan = student(&db, 2, "Иван").await;
        let petr = student(&db, 3, "Пётр").await;
        let board_lesson = lesson_of(&db, &ivan, tomorrow(11)).await;
        let other_lesson = lesson_of(&db, &petr, tomorrow(12)).await;

        // Старая кнопка «К уроку» с экрана доски не закрывает чужой живой
        // черновик и открывает карточку своего урока.
        board_screen(&config, &db, board_lesson, None).await.unwrap();
        attach_screen(&config, &db, other_lesson, None).await.unwrap();
        let screen = leave_board_prompt(&config, &db, board_lesson)
            .await
            .unwrap();
        assert!(screen.text.starts_with("Иван\n"));
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((other_lesson, DraftKind::Homework))
        );
        assert_eq!(db.board_homework_count(board_lesson).await.unwrap(), 0);

        // Свой черновик доски закрывается: следующее сообщение уже не станет
        // заданием, а карточка урока показывается.
        board_screen(&config, &db, board_lesson, None).await.unwrap();
        let screen = leave_board_prompt(&config, &db, board_lesson)
            .await
            .unwrap();
        assert!(screen.text.starts_with("Иван\n"));
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);
        assert_eq!(db.board_homework_count(board_lesson).await.unwrap(), 0);

        // Чужой кабинет по такой кнопке урок не открывает.
        db.bootstrap_owner(config.id).await.unwrap();
        let screen = leave_board_prompt(&config, &db.scoped(99), board_lesson)
            .await
            .unwrap();
        assert_eq!(screen.text, "Урок не найден");

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn due_screens_offer_days_and_times() {
        let (db, path) = open("due-screens").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Выбор дня: 14 дней подряд, «Назад» — к карточке урока.
        let screen = due_days_screen(&config, &db, id).await.unwrap();
        let lesson = db.lesson(id).await.unwrap().unwrap();
        assert!(screen.text.starts_with(&format!(
            "Иван, {}: выберите день срока",
            text::moment(config.local(lesson.starts_at))
        )));
        let today = config.now().naive_local().date();
        let mut expected: Vec<(String, String)> = (0..14)
            .map(|i| today + TimeDelta::days(i))
            .map(|date| {
                (
                    text::day_button(date),
                    format!("ud:{id}:{}", date.format("%Y%m%d")),
                )
            })
            .collect();
        expected.push(("« Назад".to_string(), format!("ls:{id}")));
        expected.push(("Выйти".to_string(), "x".to_string()));
        assert_eq!(buttons(&screen), expected);

        // Выбор времени будущего дня: вся сетка 00:00–23:00 плюс 23:59,
        // «Назад» — к выбору дня.
        let day = tomorrow(12).date();
        let screen = due_times_screen(&config, &db, id, day).await.unwrap();
        assert_eq!(
            screen.text,
            format!("Иван, {}: выберите время срока", text::day_button(day))
        );
        let mut expected: Vec<(String, String)> = (0..24u32)
            .map(|h| day.and_hms_opt(h, 0, 0).unwrap())
            .chain(std::iter::once(day.and_hms_opt(23, 59, 0).unwrap()))
            .map(|start| {
                (
                    text::time(start),
                    format!("ut:{id}:{}", start.format("%Y%m%d%H%M")),
                )
            })
            .collect();
        expected.push(("« Назад".to_string(), format!("hu:{id}")));
        expected.push(("Выйти".to_string(), "x".to_string()));
        assert_eq!(buttons(&screen), expected);

        // Сегодня: только будущие времена (ожидание считаем тем же часом, что и экран).
        let now = config.now().naive_local();
        let today = now.date();
        let screen = due_times_screen(&config, &db, id, today).await.unwrap();
        let expected: Vec<String> = (0..24u32)
            .map(|h| today.and_hms_opt(h, 0, 0).unwrap())
            .chain(std::iter::once(today.and_hms_opt(23, 59, 0).unwrap()))
            .filter(|start| *start > now)
            .map(|start| format!("ut:{id}:{}", start.format("%Y%m%d%H%M")))
            .collect();
        let data: Vec<String> = buttons(&screen)
            .into_iter()
            .map(|(_, data)| data)
            .filter(|data| data.starts_with("ut:"))
            .collect();
        assert_eq!(data, expected);

        // День целиком в прошлом: уведомление и назад к выбору дня.
        let yesterday = today - TimeDelta::days(1);
        let screen = due_times_screen(&config, &db, id, yesterday).await.unwrap();
        assert_eq!(
            screen.text,
            format!("Иван: на {} время уже прошло", text::date(yesterday))
        );
        assert_eq!(
            buttons(&screen),
            [
                ("« Назад".to_string(), format!("hu:{id}")),
                ("Выйти".to_string(), "x".to_string()),
            ]
        );

        // Несуществующий урок.
        let screen = due_days_screen(&config, &db, id + 100).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());
        let screen = due_times_screen(&config, &db, id + 100, day)
            .await
            .unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());

        // Отменённый урок: отказ с возвратом к карточке.
        cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = due_days_screen(&config, &db, id).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        let screen = due_times_screen(&config, &db, id, day).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn set_due_screen_sets_and_clears() {
        let (db, path) = open("set-due").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();

        // Установка: срок в базе, карточка со сроком и кнопкой снятия.
        let screen = set_due(&config, &db, id, Some(tomorrow(18)))
            .await
            .unwrap();
        assert!(
            screen
                .text
                .contains(&format!("⏰ Срок: {}", text::moment(tomorrow(18))))
        );
        assert!(screen.text.contains("Сдали: 0 из 1"));
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(tomorrow(18).and_utc())
        );
        assert!(
            buttons(&screen).contains(&("Убрать срок".to_string(), format!("ux:{id}")))
        );

        // Прошедшее время: отказ, срок не изменился.
        let screen = set_due(
            &config,
            &db,
            id,
            Some(config.now().naive_local() - TimeDelta::hours(1)),
        )
        .await
        .unwrap();
        assert_eq!(screen.text, "Срок уже прошёл");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(tomorrow(18).and_utc())
        );

        // Снятие: срок убран, кнопки «Убрать срок» больше нет.
        let screen = set_due(&config, &db, id, None).await.unwrap();
        assert_eq!(db.lesson(id).await.unwrap().unwrap().homework_due, None);
        assert!(screen.text.contains("⏰ Срок: не задан"));
        assert!(
            !buttons(&screen)
                .iter()
                .any(|(text, _)| text == "Убрать срок")
        );

        // Несуществующий урок.
        let screen = set_due(&config, &db, id + 100, None).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());

        // Отменённый урок: отказ, срок не изменился.
        cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = set_due(&config, &db, id, Some(tomorrow(18)))
            .await
            .unwrap();
        assert_eq!(screen.text, "Урок отменён");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        assert_eq!(db.lesson(id).await.unwrap().unwrap().homework_due, None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submit_screen_checks_owner_and_status() {
        let (db, path) = open("submit-screen").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;

        let screen = submit_screen(&config, &db, &ivan, foreign).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        let screen = submit_screen(&config, &db, &ivan, own + 100).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");

        let screen = submit_screen(&config, &db, &ivan, own).await.unwrap();
        assert!(screen.text.contains("Прикреплено: 0"));
        assert_eq!(
            db.draft(ivan.user_id, now_utc(&config)).await.unwrap(),
            Some((own, DraftKind::Submission))
        );
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("hd:{own}"))]
        );

        cancel(&bot(), &config, &db, own, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = submit_screen(&config, &db, &ivan, own).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submit_screen_shows_due_and_submission() {
        let (db, path) = open("submit-screen-due").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        db.set_homework_due(id, Some(tomorrow(18).and_utc()))
            .await
            .unwrap();

        let screen = submit_screen(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains("⏰ Срок:"));
        assert!(screen.text.contains("❌ Не сдано"));
        assert!(screen.text.contains("Прикреплено: 0"));
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("hd:{id}"))]
        );

        // После сдачи экран показывает факт сдачи.
        db.mark_submitted(id, ivan.id, now_utc(&config))
            .await
            .unwrap();
        let screen = submit_screen(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains("✅ Сдано"));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attach_submission_saves_work_and_extends_draft() {
        let (db, path) = open("attach-submission").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let msg = text_message(ivan.user_id, "Решение");

        // Без черновика сообщение не перехватывается.
        assert!(
            attach_submission(&config, &db, &ivan, &msg)
                .await
                .unwrap()
                .is_none()
        );

        // Черновик почти истёк: прикрепление продлевает его на полчаса.
        db.start_draft(
            ivan.user_id,
            id,
            DraftKind::Submission,
            now_utc(&config) + TimeDelta::seconds(1),
        )
        .await
        .unwrap();
        let screen = attach_submission(&config, &db, &ivan, &msg)
            .await
            .unwrap()
            .unwrap();
        assert!(screen.text.contains("Всего: 1"));
        assert_eq!(db.student_work_count(id, ivan.id).await.unwrap(), 1);
        assert_eq!(
            db.draft(ivan.user_id, now_utc(&config) + TimeDelta::minutes(10))
                .await
                .unwrap(),
            Some((id, DraftKind::Submission))
        );
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("hd:{id}"))]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_menu_offers_submission_and_works() {
        let (db, path) = open("student-menu").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert_eq!(screen.text, "Задания нет");
        assert!(buttons(&screen).is_empty());

        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains("Ваши уроки: /my"));
        assert_eq!(
            buttons(&screen),
            [("Сдать работу".to_string(), format!("hb:{id}"))]
        );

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
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert_eq!(
            buttons(&screen),
            [
                ("Сдать работу".to_string(), format!("hb:{id}")),
                ("Домашнее задание".to_string(), format!("hr:{id}")),
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_menu_hides_foreign_lesson() {
        let (db, path) = open("student-menu-foreign").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;
        db.add_homework(
            foreign,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();

        // Чужой урок выглядит как несуществующий: ни названия, ни кнопок.
        let screen = student_menu(&config, &db, &ivan, foreign).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());

        // Свой урок по-прежнему показывает меню.
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            own,
            MaterialKind::Text,
            None,
            Some("Читать гл. 2"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = student_menu(&config, &db, &ivan, own).await.unwrap();
        assert!(screen.text.contains("Ваши уроки: /my"));
        assert_eq!(
            buttons(&screen),
            [("Сдать работу".to_string(), format!("hb:{own}"))]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_menu_shows_due_and_submission() {
        let (db, path) = open("student-menu-due").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();

        // Без срока: только факт сдачи, кнопки не меняются.
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains("❌ Не сдано"));
        assert!(!screen.text.contains("⏰ Срок"));
        assert_eq!(
            buttons(&screen),
            [("Сдать работу".to_string(), format!("hb:{id}"))]
        );

        // Срок задан: строка срока и «не сдано».
        db.set_homework_due(id, Some(tomorrow(18).and_utc()))
            .await
            .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(
            screen
                .text
                .contains(&format!("⏰ Срок: {}", text::moment(tomorrow(18))))
        );
        assert!(screen.text.contains("❌ Не сдано"));

        // Сдано до срока: время сдачи, без «поздно».
        db.mark_submitted(id, ivan.id, now_utc(&config))
            .await
            .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains(&format!(
            "✅ Сдано {}",
            text::time(config.local(now_utc(&config)))
        )));
        assert!(!screen.text.contains("(поздно)"));

        // Срок в прошлом (база не проверяет): сдача считается поздней.
        db.set_homework_due(id, Some(now_utc(&config) - TimeDelta::hours(2)))
            .await
            .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains("✅ Сдано"));
        assert!(screen.text.contains("(поздно)"));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn clear_removes_disk_files() {
        let (db, path) = open("bot-clear").await;
        let mut config = config();
        config.uploads_dir =
            std::env::temp_dir().join(format!("bot-test-bot-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // По файлу на диске у материалов и у задания.
        let material = storage::save(&config.uploads_dir, b"data").await.unwrap();
        let homework_file = storage::save(&config.uploads_dir, b"data").await.unwrap();
        db.add_material_file(
            id,
            MaterialKind::Document,
            "материал.pdf",
            "application/pdf",
            material.size as i64,
            &material.name,
            None,
            now_utc(&config),
        )
        .await
        .unwrap();
        db.add_homework_file(
            id,
            MaterialKind::Document,
            "задание.pdf",
            "application/pdf",
            homework_file.size as i64,
            &homework_file.name,
            None,
            now_utc(&config),
        )
        .await
        .unwrap();

        let screen = crate::bot::materials::clear(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Удалено: 1 материал"));
        let screen = clear(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Удалено: 1 задание"));

        // Файлы удалены с диска, счётчики обнулены.
        assert!(!storage::path(&config.uploads_dir, &material.name).exists());
        assert!(!storage::path(&config.uploads_dir, &homework_file.name).exists());
        assert_eq!(db.material_count(id).await.unwrap(), 0);
        assert_eq!(db.homework_count(id).await.unwrap(), 0);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn overview_screen_lines_buttons_and_order() {
        let (db, path) = open("overview-screen").await;
        let config = config();

        // Пусто: подсказка без кнопок.
        let screen = overview_screen(&config, &db).await.unwrap();
        assert_eq!(
            screen.text,
            "📝 ДЗ пока нет: прикрепите задание кнопкой «📝 ДЗ» у урока"
        );
        assert!(buttons(&screen).is_empty());

        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let a = lesson_of(&db, &ivan, tomorrow(11)).await;
        let b = lesson_of(&db, &maria, tomorrow(13)).await;
        for id in [a, b] {
            db.add_homework(
                id,
                MaterialKind::Text,
                None,
                Some("Читать гл. 1"),
                now_utc(&config),
            )
            .await
            .unwrap();
        }
        db.set_homework_due(b, Some(tomorrow(18).and_utc()))
            .await
            .unwrap();
        // Урок без задания в обзор не попадает.
        lesson_of(&db, &ivan, tomorrow(15)).await;

        let screen = overview_screen(&config, &db).await.unwrap();
        let lines: Vec<_> = screen.text.lines().collect();
        assert_eq!(lines[0], "📝 ДЗ: кто сдал, кто нет");
        assert_eq!(lines.len(), 3);
        // Со сроком — раньше; без срока — в конце (порядок базы, NULLS LAST).
        assert_eq!(
            lines[1],
            format!(
                "Мария — {} — ⏰ {} — Сдали: 0 из 1",
                text::short_moment(tomorrow(13)),
                text::short_moment(tomorrow(18))
            )
        );
        assert_eq!(
            lines[2],
            format!(
                "Иван — {} — ⏰ без срока — Сдали: 0 из 1",
                text::short_moment(tomorrow(11))
            )
        );
        assert_eq!(
            buttons(&screen),
            [
                (
                    format!("{} Мария", text::short_moment(tomorrow(13))),
                    format!("ls:{b}"),
                ),
                (
                    format!("{} Иван", text::short_moment(tomorrow(11))),
                    format!("ls:{a}"),
                ),
            ]
        );

        // Сдача меняет счётчик в строке.
        db.mark_submitted(b, maria.id, now_utc(&config))
            .await
            .unwrap();
        let screen = overview_screen(&config, &db).await.unwrap();
        assert!(screen.text.contains(&format!(
            "Мария — {} — ⏰ {} — Сдали: 1 из 1",
            text::short_moment(tomorrow(13)),
            text::short_moment(tomorrow(18))
        )));

        // Отменённый урок исчезает; групповой — «👥» и счётчики по участникам.
        cancel(&bot(), &config, &db, b, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let group = db.upsert_group("Python").await.unwrap();
        db.toggle_member(group.id, ivan.id).await.unwrap();
        db.toggle_member(group.id, maria.id).await.unwrap();
        let g = booking::commit(
            &bot(),
            &config,
            &db,
            Who::Group(group.id),
            tomorrow(16),
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id;
        db.add_homework(
            g,
            MaterialKind::Text,
            None,
            Some("Читать гл. 2"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = overview_screen(&config, &db).await.unwrap();
        let lines: Vec<_> = screen.text.lines().collect();
        assert_eq!(lines.len(), 3);
        assert_eq!(
            lines[1],
            format!(
                "Иван — {} — ⏰ без срока — Сдали: 0 из 1",
                text::short_moment(tomorrow(11))
            )
        );
        assert_eq!(
            lines[2],
            format!(
                "👥 Python — {} — ⏰ без срока — Сдали: 0 из 2",
                text::short_moment(tomorrow(16))
            )
        );
        assert!(!screen.text.contains("Мария"));
        let _ = std::fs::remove_file(&path);
    }
}
