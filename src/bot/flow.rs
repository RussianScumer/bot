//! Запись урока кнопками: ученик или группа → день → время → повтор → подтверждение.
//!
//! Всё состояние диалога лежит в `callback_data` нажатой кнопки, а не в памяти бота,
//! поэтому кнопки старого сообщения работают и после перезапуска.

use super::commands::PARENT_HINT;
use super::groups;
use super::homework;
use super::keyboards::{button, menu, none};
use super::lessons;
use super::materials;
use super::reschedule;
use super::role::Role;
use super::stream;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::Who;
use crate::service::{Refusal, Target, booking, group_title, target};
use crate::text;
use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime};
use std::sync::Arc;
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{InlineKeyboardMarkup, MessageId},
};

/// На сколько дней вперёд предлагать даты.
pub(super) const DAYS_AHEAD: u64 = 14;

/// Варианты повтора в неделях, 1 — разово.
const REPEATS: [u32; 4] = [1, 4, 8, 12];

/// Сообщение с кнопками. Команда отправляет его новым сообщением, нажатие кнопки
/// редактирует им старое, поэтому каждый экран строится одной функцией.
pub struct Screen {
    pub text: String,
    pub keyboard: InlineKeyboardMarkup,
}

impl Screen {
    pub fn new(text: impl Into<String>, keyboard: InlineKeyboardMarkup) -> Screen {
        Screen {
            text: text.into(),
            keyboard,
        }
    }

    /// Итог или отказ: текст, «назад» (если есть куда) и «выйти».
    pub(super) fn notice(text: impl Into<String>, back: Option<Action>) -> Screen {
        Screen::new(text, menu(Vec::new(), 1, back))
    }
}

pub async fn on_callback(
    bot: Bot,
    q: CallbackQuery,
    config: Arc<Config>,
    db: Db,
) -> ResponseResult<()> {
    let action = match q.data.as_deref().unwrap_or("").parse::<Action>() {
        Ok(action) => action,
        Err(err) => {
            log::warn!("{err}: {:?}", q.data);
            answer(&bot, &q, None).await;
            return Ok(());
        }
    };
    let role = match Role::of(&config, &db, q.from.id.0 as i64).await {
        Ok(role) => role,
        Err(err) => {
            log::error!("Не удалось узнать, кто нажал {action}: {err:#}");
            answer(&bot, &q, Some("Что-то пошло не так, попробуйте ещё раз")).await;
            return Ok(());
        }
    };

    // Все права здесь: репетитор может всё, ученик — «не смогу прийти», материалы
    // и ДЗ своих уроков (что урок его, проверяют `cant_come`, `materials::show`
    // и `homework`), родитель — только подсказка про /children, остальные ничего.
    match (role, action) {
        // Материалы приходят новыми сообщениями, а нажатое остаётся как было.
        (Role::Tutor, Action::ShowMaterials { lesson_id }) => {
            let reply = materials::show(&bot, &config, &db, config.id, None, lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            Ok(())
        }
        (Role::Student(student), Action::ShowMaterials { lesson_id }) => {
            let user_id = student.user_id;
            let reply = materials::show(&bot, &config, &db, user_id, Some(&student), lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            Ok(())
        }
        // Задание и работы тоже приходят новыми сообщениями.
        (Role::Tutor, Action::ShowHomework { lesson_id }) => {
            let reply = homework::show(&bot, &config, &db, config.id, None, lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            Ok(())
        }
        (Role::Tutor, Action::ShowWorks { lesson_id }) => {
            let reply = homework::show_works(&bot, &config, &db, config.id, None, lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            Ok(())
        }
        // Ученик: файлы новыми сообщениями, нажатое становится меню ДЗ.
        (Role::Student(student), Action::ShowHomework { lesson_id }) => {
            let user_id = student.user_id;
            let reply = homework::show(&bot, &config, &db, user_id, Some(&student), lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            let Some(message) = &q.message else {
                return Ok(());
            };
            let screen = homework::student_menu(&config, &db, &student, lesson_id)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось обработать нажатие {action}: {err:#}");
                    Screen::notice("Что-то пошло не так, попробуйте ещё раз", None)
                });
            edit(&bot, message.chat().id, message.id(), screen).await
        }
        (Role::Student(student), Action::ShowWorks { lesson_id }) => {
            let user_id = student.user_id;
            let reply = homework::show_works(&bot, &config, &db, user_id, Some(&student), lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            let Some(message) = &q.message else {
                return Ok(());
            };
            let screen = homework::student_menu(&config, &db, &student, lesson_id)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось обработать нажатие {action}: {err:#}");
                    Screen::notice("Что-то пошло не так, попробуйте ещё раз", None)
                });
            edit(&bot, message.chat().id, message.id(), screen).await
        }
        (Role::Student(student), Action::BeginSubmission { lesson_id }) => {
            answer(&bot, &q, None).await;
            let Some(message) = &q.message else {
                return Ok(());
            };
            let screen = homework::submit_screen(&config, &db, &student, lesson_id)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось обработать нажатие {action}: {err:#}");
                    Screen::notice("Что-то пошло не так, попробуйте ещё раз", None)
                });
            edit(&bot, message.chat().id, message.id(), screen).await
        }
        (Role::Student(student), Action::SubmissionDone { lesson_id }) => {
            answer(&bot, &q, None).await;
            let Some(message) = &q.message else {
                return Ok(());
            };
            let screen = homework::submit_done(&bot, &config, &db, &student, lesson_id)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось обработать нажатие {action}: {err:#}");
                    Screen::notice("Что-то пошло не так, попробуйте ещё раз", None)
                });
            edit(&bot, message.chat().id, message.id(), screen).await
        }
        (Role::Tutor, action) => {
            // Репетитор узнаётся без сети, так что Telegram отвечаем первым же запросом,
            // иначе на кнопке крутятся часики.
            answer(&bot, &q, None).await;
            let Some(message) = &q.message else {
                return Ok(());
            };
            let screen = tutor_screen(&bot, &config, &db, action)
                .await
                .unwrap_or_else(|err| {
                    log::error!("Не удалось обработать нажатие {action}: {err:#}");
                    Screen::notice("Что-то пошло не так, попробуйте ещё раз", None)
                });
            edit(&bot, message.chat().id, message.id(), screen).await
        }
        (Role::Student(student), Action::CantCome { lesson_id }) => {
            let reply = lessons::cant_come(&bot, &config, &db, &student, lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action).as_str())).await;
            Ok(())
        }
        // Родителю действий в боте нет: временная подсказка до команды /children.
        (Role::Parent(_), action) => {
            log::warn!("Нажатие {action} от родителя {}", q.from.id);
            answer(&bot, &q, Some(PARENT_HINT)).await;
            Ok(())
        }
        (Role::Student(_) | Role::Stranger, action) => {
            log::warn!("Чужое нажатие {action} от {}", q.from.id);
            answer(&bot, &q, Some("Эта кнопка не для вас")).await;
            Ok(())
        }
    }
}

/// Ответ на нажатие ученика или ошибка, которая логируется и заменяется общим ответом.
fn reply_or_log(reply: Result<String>, action: Action) -> String {
    reply.unwrap_or_else(|err| {
        log::error!("Не удалось обработать нажатие {action}: {err:#}");
        "Что-то пошло не так, попробуйте ещё раз".to_string()
    })
}

/// Экран, которым репетитор заменит сообщение с нажатой кнопкой.
async fn tutor_screen(bot: &Bot, config: &Config, db: &Db, action: Action) -> Result<Screen> {
    match action {
        Action::AddLesson => students_screen(db).await,
        Action::PickStudent { who } => days_screen(config, db, who).await,
        Action::PickDay { who, date } => times_screen(config, db, who, date).await,
        Action::PickTime { who, start } => repeat_screen(config, db, who, start).await,
        Action::PickRepeat { who, start, weeks } => {
            confirm_screen(config, db, who, start, weeks, None).await
        }
        Action::ConfirmSeries {
            who,
            start,
            weeks,
            skip_taken,
        } => save(bot, config, db, who, start, weeks, skip_taken).await,
        Action::UndoMove {
            lesson_id,
            back_to,
            until,
            series_id,
        } => reschedule::undo(bot, config, db, lesson_id, back_to, until, series_id).await,
        Action::Week { monday } => lessons::week_screen(config, db, monday).await,
        Action::OpenLesson { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::AskCancel {
            lesson_id,
            whole_series,
        } => lessons::ask_cancel_screen(config, db, lesson_id, whole_series).await,
        Action::CancelLesson {
            lesson_id,
            whole_series,
        } => lessons::cancel(bot, config, db, lesson_id, whole_series).await,
        Action::MoveLesson { lesson_id } => reschedule::start_screen(config, db, lesson_id).await,
        Action::MovePickDay {
            lesson_id,
            whole_series,
        } => reschedule::days_screen(config, db, lesson_id, whole_series).await,
        Action::MovePickTime {
            lesson_id,
            whole_series,
            date,
        } => reschedule::times_screen(config, db, lesson_id, whole_series, date).await,
        Action::MoveConfirm {
            lesson_id,
            whole_series,
            start,
        } => reschedule::confirm_screen(config, db, lesson_id, whole_series, start, None).await,
        Action::Reschedule {
            lesson_id,
            whole_series,
            start,
            skip_taken,
        } => reschedule::save(bot, config, db, lesson_id, whole_series, start, skip_taken).await,
        Action::SwapConfirm { lesson_id, start } => {
            reschedule::swap_confirm_screen(config, db, lesson_id, start, None).await
        }
        Action::DoSwap { lesson_id, start } => {
            reschedule::swap_save(bot, config, db, lesson_id, start).await
        }
        // Кнопка ученика: у репетитора её быть не должно.
        Action::CantCome { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::AttachMaterials { lesson_id } => {
            materials::attach_screen(config, db, lesson_id, None).await
        }
        Action::MaterialsDone { lesson_id } => materials::done(config, db, lesson_id).await,
        Action::ClearMaterials { lesson_id } => materials::clear(config, db, lesson_id).await,
        // Обрабатывается в `on_callback` без смены экрана.
        Action::ShowMaterials { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::AttachHomework { lesson_id } => {
            homework::attach_screen(config, db, lesson_id, None).await
        }
        Action::HomeworkDone { lesson_id } => homework::done(bot, config, db, lesson_id).await,
        Action::ClearHomework { lesson_id } => homework::clear(config, db, lesson_id).await,
        // Обрабатываются в `on_callback` без смены экрана.
        Action::ShowHomework { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::ShowWorks { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        // Кнопки ученика: у репетитора их быть не должно.
        Action::BeginSubmission { lesson_id } => {
            lessons::lesson_screen(config, db, lesson_id).await
        }
        Action::SubmissionDone { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::StreamLink { lesson_id } => stream::link_screen(config, db, lesson_id, None).await,
        Action::ClearStreamLink { lesson_id } => stream::clear(config, db, lesson_id).await,
        Action::GroupMembers { group_id } => groups::members_screen(config, db, group_id).await,
        Action::ToggleMember {
            group_id,
            student_id,
        } => groups::toggle(bot, config, db, group_id, student_id).await,
        Action::Abort => Ok(Screen::new("Ничего не изменено", none())),
    }
}

/// Отвечает на нажатие; `text` показывается всплывающей подсказкой.
/// После перезапуска старые нажатия приходят просроченными, и ответить на них
/// уже нельзя. Само нажатие от этого не хуже, поэтому только логируем.
async fn answer(bot: &Bot, q: &CallbackQuery, text: Option<&str>) {
    let mut request = bot.answer_callback_query(q.id.clone());
    if let Some(text) = text {
        request = request.text(text);
    }
    if let Err(err) = request.await {
        log::warn!("Не удалось ответить на нажатие: {err}");
    }
}

/// Меняет сообщение на `screen`. Повторное нажатие той же кнопки даёт тот же текст,
/// и Telegram отвечает ошибкой «message is not modified»: её достаточно залогировать.
async fn edit(
    bot: &Bot,
    chat_id: ChatId,
    message_id: MessageId,
    screen: Screen,
) -> ResponseResult<()> {
    let result = bot
        .edit_message_text(chat_id, message_id, screen.text)
        .reply_markup(screen.keyboard)
        .await;
    match result {
        Ok(_) => Ok(()),
        Err(RequestError::Api(ApiError::MessageNotModified)) => {
            log::debug!("Сообщение {message_id} не изменилось");
            Ok(())
        }
        Err(err) => Err(err),
    }
}

/// Первый экран `/add`: активные ученики, затем группы.
pub async fn students_screen(db: &Db) -> Result<Screen> {
    let students = db.active_students().await?;
    let groups = db.groups().await?;
    if students.is_empty() && groups.is_empty() {
        return Ok(Screen::notice(
            "Учеников пока нет. Добавьте ученика: /addstudent",
            None,
        ));
    }
    let students = students.into_iter().map(|s| {
        button(
            s.name,
            Action::PickStudent {
                who: Who::Student(s.id),
            },
        )
    });
    let groups = groups.into_iter().map(|g| {
        button(
            group_title(&g.name),
            Action::PickStudent {
                who: Who::Group(g.id),
            },
        )
    });
    let buttons = students.chain(groups).collect();
    Ok(Screen::new("Кого записать?", menu(buttons, 2, None)))
}

/// Ближайшие дни, где есть хоть одно свободное время. Это же первый экран записи
/// урока группы.
pub async fn days_screen(config: &Config, db: &Db, who: Who) -> Result<Screen> {
    let Some(target) = target(db, who).await? else {
        return Ok(gone(who));
    };
    let title = target.title();
    let today = config.now().naive_local().date();
    let days = booking::free_days(config, db, today, DAYS_AHEAD as u32).await?;

    let back = Some(Action::AddLesson);
    let buttons: Vec<_> = days
        .into_iter()
        .map(|(date, _)| button(text::day_button(date), Action::PickDay { who, date }))
        .collect();
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!(
                "{}: в ближайшие {DAYS_AHEAD} дней свободного времени нет",
                title
            ),
            back,
        ));
    }
    Ok(Screen::new(
        format!("{}: выберите день", title),
        menu(buttons, 3, back),
    ))
}

async fn times_screen(config: &Config, db: &Db, who: Who, date: NaiveDate) -> Result<Screen> {
    let Some(target) = target(db, who).await? else {
        return Ok(gone(who));
    };
    let title = target.title();
    let starts = booking::free_days(config, db, date, 1)
        .await?
        .into_iter()
        .next()
        .map(|(_, starts)| starts)
        .unwrap_or_default();

    let back = Some(Action::PickStudent { who });
    let buttons: Vec<_> = starts
        .into_iter()
        .map(|start| button(text::time(start), Action::PickTime { who, start }))
        .collect();
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!(
                "{}: на {} свободного времени уже нет",
                title,
                text::date(date)
            ),
            back,
        ));
    }
    Ok(Screen::new(
        format!("{}, {}: выберите время", title, text::day_button(date)),
        menu(buttons, 4, back),
    ))
}

async fn repeat_screen(config: &Config, db: &Db, who: Who, start: NaiveDateTime) -> Result<Screen> {
    let Some(target) = target(db, who).await? else {
        return Ok(gone(who));
    };
    let title = target.title();
    let back = Some(Action::PickDay {
        who,
        date: start.date(),
    });
    if start < config.now().naive_local() {
        return Ok(Screen::notice("Это время уже прошло", back));
    }
    let buttons = REPEATS
        .into_iter()
        .map(|weeks| {
            let label = match weeks {
                1 => "Разово".to_string(),
                _ => text::count(weeks as usize, ["неделя", "недели", "недель"]),
            };
            button(label, Action::PickRepeat { who, start, weeks })
        })
        .collect();
    Ok(Screen::new(
        format!("{}, {}. Повторять?", title, text::moment(start)),
        menu(buttons, 2, back),
    ))
}

/// Экран подтверждения. `warning` — почему он показан снова вместо сохранения.
async fn confirm_screen(
    config: &Config,
    db: &Db,
    who: Who,
    start: NaiveDateTime,
    weeks: u32,
    warning: Option<&str>,
) -> Result<Screen> {
    let prepared = match booking::prepare(config, db, who, start, weeks).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(refused(who, start, refusal)),
    };
    let title = prepared.target.title();
    let back = Some(Action::PickTime { who, start });

    let mut lines = Vec::new();
    if let Some(warning) = warning {
        lines.push(warning.to_string());
    }
    lines.push(format!("{}: {}", title, prepared.summary()));
    let (starts, check) = (&prepared.starts, &prepared.check);

    let mut buttons = Vec::new();
    if check.taken.is_empty() {
        lines.push("Создать?".to_string());
        buttons.push(button(
            "Создать",
            Action::ConfirmSeries {
                who,
                start,
                weeks,
                skip_taken: false,
            },
        ));
    } else if check.free.is_empty() {
        lines.push("Это время занято".to_string());
    } else {
        lines.push(format!("Заняты: {}", text::dates(&check.taken)));
        lines.push(format!("Свободны {} из {}", check.free.len(), starts.len()));
        buttons.push(button(
            "Создать только свободные",
            Action::ConfirmSeries {
                who,
                start,
                weeks,
                skip_taken: true,
            },
        ));
    }
    Ok(Screen::new(lines.join("\n"), menu(buttons, 1, back)))
}

/// Сохраняет уроки и уведомляет ученика; участникам группы ничего не шлёт. Всё проверяется заново: кнопка могла
/// пролежать долго, а её данные мог подделать клиент.
async fn save(
    bot: &Bot,
    config: &Config,
    db: &Db,
    who: Who,
    start: NaiveDateTime,
    weeks: u32,
    skip_taken: bool,
) -> Result<Screen> {
    let booked = match booking::commit(bot, config, db, who, start, weeks, skip_taken).await? {
        Ok(booked) => booked,
        Err(Refusal::Changed) => {
            let changed = Refusal::Changed.text();
            return confirm_screen(config, db, who, start, weeks, Some(&changed)).await;
        }
        Err(refusal) => return Ok(refused(who, start, refusal)),
    };
    // Группу репетитор наполняет сразу после создания её уроков.
    let mut rows = Vec::new();
    if let Target::Group(group) = &booked.target {
        rows.push(vec![button(
            "👥 Состав группы",
            Action::GroupMembers { group_id: group.id },
        )]);
    }
    // Материалы удобно прикрепить сразу, к первому уроку серии; к остальным —
    // из карточки урока.
    if let Some(first) = booked.lessons.first() {
        rows.push(vec![button(
            "📎 Материалы к первому уроку",
            Action::AttachMaterials {
                lesson_id: first.id,
            },
        )]);
    }
    Ok(Screen::new(
        booked.done_text(),
        InlineKeyboardMarkup::new(rows),
    ))
}

fn gone(who: Who) -> Screen {
    let text = match who {
        Who::Student(_) => "Ученика нет в списке",
        Who::Group(_) => "Группы нет в списке",
    };
    Screen::notice(text, Some(Action::AddLesson))
}

/// Экран отказа записи: «ученика/группы нет» ведёт к списку, остальное — к выбору времени.
fn refused(who: Who, start: NaiveDateTime, refusal: Refusal) -> Screen {
    match refusal {
        Refusal::NotFound(text) => Screen::notice(text, Some(Action::AddLesson)),
        other => Screen::notice(other.text(), Some(Action::PickTime { who, start })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Student, User};
    use teloxide::types::InlineKeyboardButtonKind;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-flow-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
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

    #[tokio::test]
    async fn students_screen_lists_students_then_groups() {
        let (db, path) = open("screen").await;
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        db.deactivate_student(petr.user_id).await.unwrap();
        let group = db.upsert_group("Python").await.unwrap();

        let screen = students_screen(&db).await.unwrap();
        let buttons: Vec<(String, String)> = screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(data) => (b.text.clone(), data.clone()),
                other => panic!("не кнопка с данными: {other:?}"),
            })
            .collect();
        assert_eq!(
            buttons,
            [
                ("Иван".to_string(), format!("st:{}", ivan.id)),
                ("👥 Python".to_string(), format!("st:g{}", group.id)),
                ("Выйти".to_string(), "x".to_string()),
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn target_finds_active_student_or_group() {
        let (db, path) = open("target").await;
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        db.deactivate_student(petr.user_id).await.unwrap();
        let group = db.upsert_group("Python").await.unwrap();

        let found = target(&db, Who::Student(ivan.id)).await.unwrap().unwrap();
        assert_eq!(found.title(), "Иван");
        assert!(target(&db, Who::Student(petr.id)).await.unwrap().is_none());
        let found = target(&db, Who::Group(group.id)).await.unwrap().unwrap();
        assert_eq!(found.title(), "👥 Python");
        assert!(
            target(&db, Who::Group(group.id + 1000))
                .await
                .unwrap()
                .is_none()
        );
        let _ = std::fs::remove_file(&path);
    }
}
