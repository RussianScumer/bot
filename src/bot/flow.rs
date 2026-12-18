//! Запись урока кнопками: ученик или группа → день → время → повтор → подтверждение.
//!
//! Всё состояние диалога лежит в `callback_data` нажатой кнопки, а не в памяти бота,
//! поэтому кнопки старого сообщения работают и после перезапуска.

use super::commands::PARENT_HINT;
use super::context::AppContext;
use super::duration;
use super::groups;
use super::homework;
use super::keyboards::{button, menu, none};
use super::lessons;
use super::materials;
use super::reschedule;
use super::role::Role;
use super::stream::{self, LinkKind};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::Who;
use crate::service::{Refusal, Target, booking, group_title, target};
use crate::text;
use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime};
use teloxide::{
    ApiError, RequestError,
    prelude::*,
    types::{ChatId, InlineKeyboardMarkup, MessageId},
};

/// На сколько дней вперёд предлагать даты.
pub(super) const DAYS_AHEAD: u64 = 14;

/// Варианты повтора в неделях, 1 — разово.
const REPEATS: [u32; 4] = [1, 4, 8, 12];

/// Ответ на кнопку кабинета в общем чате: правка сообщения опубликовала бы
/// имена, уроки и другие данные кабинета.
const CALLBACK_PRIVATE: &str = "Кнопки кабинета работают только в личном чате с ботом";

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
    ctx: AppContext,
) -> ResponseResult<()> {
    let action = match q.data.as_deref().unwrap_or("").parse::<Action>() {
        Ok(action) => action,
        Err(err) => {
            log::warn!("Не удалось разобрать нажатие: {err}");
            answer(&bot, &q, None).await;
            return Ok(());
        }
    };
    // Кнопки из группы или чужого чата отвечают подсказкой и ничего не правят:
    // иначе экран кабинета с учениками, уроками или материалами попал бы в чат.
    if let Some(message) = q.message.as_ref() {
        let owner = ChatId(q.from.id.0 as i64);
        if !message.chat().is_private() || message.chat().id != owner {
            log::warn!("Нажатие {action} не в личном чате с отправителем от {}", q.from.id);
            answer(&bot, &q, Some(CALLBACK_PRIVATE)).await;
            return Ok(());
        }
    }
    // Мастер регистрации решает сам: роль ещё посторонний, кабинета нет.
    if let Action::Signup { step, revision } = action {
        return super::registration::on_callback(&bot, &q, &ctx, step, revision).await;
    }
    let current = match ctx.resolve(Some(&q.from)).await {
        Ok(current) => current,
        Err(err) => {
            log::error!("Не удалось определить кабинет {}: {err:#}", q.from.id);
            answer(&bot, &q, Some("Что-то пошло не так, попробуйте ещё раз")).await;
            return Ok(());
        }
    };
    let config = current.config;
    let db = current.db;
    let role = current.role;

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
        // Ученик отмечает сдачу задания на доске; экран ДЗ перерисовывается.
        (Role::Student(student), Action::BoardSubmitted { lesson_id }) => {
            let reply = match crate::service::homework::submit_on_board(
                &bot, &config, &db, &student, lesson_id,
            )
            .await
            {
                Ok(Ok(reply)) => reply.message.to_string(),
                Ok(Err(refusal)) => refusal.text(),
                Err(err) => {
                    log::error!("Не удалось обработать нажатие {action}: {err:#}");
                    "Что-то пошло не так, попробуйте ещё раз".to_string()
                }
            };
            answer(&bot, &q, Some(&reply)).await;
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
        // Кнопка ученика: у репетитора её быть не должно, чужую карточку не показываем.
        (Role::Tutor, Action::BoardSubmitted { .. }) => {
            log::warn!("Нажатие {action} от репетитора {}", q.from.id);
            answer(&bot, &q, Some("Эта кнопка не для вас")).await;
            Ok(())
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
        Action::SetAttendance { lesson_id, mark } => {
            lessons::set_attendance(bot, config, db, lesson_id, mark).await
        }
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
        Action::LessonDuration { lesson_id } => duration::input_screen(config, db, lesson_id).await,
        Action::SaveDuration {
            lesson_id,
            minutes,
            whole_series,
        } => duration::save(bot, config, db, lesson_id, minutes, whole_series).await,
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
        Action::AttachBoardHomework { lesson_id } => {
            homework::board_screen(config, db, lesson_id, None).await
        }
        Action::CancelBoardHomework { lesson_id } => {
            homework::leave_board_prompt(config, db, lesson_id).await
        }
        Action::HomeworkDone { lesson_id } => homework::done(bot, config, db, lesson_id).await,
        Action::ClearHomework { lesson_id } => homework::clear(config, db, lesson_id).await,
        // Обрабатываются в `on_callback` без смены экрана.
        Action::ShowHomework { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::ShowWorks { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        // Срок ДЗ: выбор дня и времени, установка и снятие срока.
        Action::HomeworkDue { lesson_id } => homework::due_days_screen(config, db, lesson_id).await,
        Action::DuePickDay { lesson_id, date } => {
            homework::due_times_screen(config, db, lesson_id, date).await
        }
        Action::DuePickTime { lesson_id, start } => {
            homework::set_due(config, db, lesson_id, Some(start)).await
        }
        Action::ClearHomeworkDue { lesson_id } => homework::set_due(config, db, lesson_id, None).await,
        // Кнопки ученика: у репетитора их быть не должно.
        Action::BeginSubmission { lesson_id } => {
            lessons::lesson_screen(config, db, lesson_id).await
        }
        // Кнопка ученика: у репетитора её быть не должно; карточку не показываем.
        Action::BoardSubmitted { .. } => Ok(Screen::notice("Эта кнопка не для вас", None)),
        Action::SubmissionDone { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::StreamLink { lesson_id } => {
            stream::link_screen(config, db, lesson_id, LinkKind::Stream, None).await
        }
        Action::ClearStreamLink { lesson_id } => {
            stream::clear(config, db, lesson_id, LinkKind::Stream).await
        }
        Action::BoardLink { lesson_id } => {
            stream::link_screen(config, db, lesson_id, LinkKind::Board, None).await
        }
        Action::ClearBoardLink { lesson_id } => {
            stream::clear(config, db, lesson_id, LinkKind::Board).await
        }
        Action::GroupMembers { group_id } => groups::members_screen(config, db, group_id).await,
        Action::ToggleMember {
            group_id,
            student_id,
        } => groups::toggle(bot, config, db, group_id, student_id).await,
        Action::Abort => Ok(Screen::new("Ничего не изменено", none())),
        // Разобрано до матрицы ролей; ветка нужна только для полноты match.
        Action::Signup { .. } => Ok(Screen::new("Регистрация кабинета недоступна", none())),
    }
}

/// Отвечает на нажатие; `text` показывается всплывающей подсказкой.
/// После перезапуска старые нажатия приходят просроченными, и ответить на них
/// уже нельзя. Само нажатие от этого не хуже, поэтому только логируем.
pub(super) async fn answer(bot: &Bot, q: &CallbackQuery, text: Option<&str>) {
    let mut request = bot.answer_callback_query(q.id.clone());
    if let Some(text) = text {
        request = request.text(text);
    }
    if request.await.is_err() {
        log::warn!("Не удалось ответить на нажатие: ошибка Telegram");
    }
}

/// Меняет сообщение на `screen`. Повторное нажатие той же кнопки даёт тот же текст,
/// и Telegram отвечает ошибкой «message is not modified»: её достаточно залогировать.
pub(super) async fn edit(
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
    let days = booking::free_days(config, db, Some(who), today, DAYS_AHEAD as u32).await?;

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
    let starts = booking::free_days(config, db, Some(who), date, 1)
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
    use crate::db::Booking;
    use crate::config::Configs;
    use crate::models::{AppSettings, Attendance, DraftKind, MaterialKind, Student, User};
    use crate::schedule::Interval;
    use crate::service::now_utc;
    use crate::web::testing;
    use axum::response::IntoResponse;
    use chrono::{NaiveTime, TimeDelta};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    use teloxide::types::{CallbackQuery, InlineKeyboardButtonKind};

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

    /// Общий конфиг процесса: разбираемые списки напоминаний нужны кэшу кабинета.
    fn config() -> Config {
        testing::config().with_behavior(|behavior| {
            behavior.reminders = vec![1440];
            behavior.payment_reminders = vec![3];
            behavior.homework_reminders = vec![24];
        })
    }

    /// Контекст диспетчера для теста: общий конфиг, свой кэш и база без кабинета.
    fn ctx(base: &Arc<Config>, db: &Db) -> AppContext {
        AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone())
    }

    /// Кабинет 1, как на старте: `tutors` и строку `users` создаёт bootstrap.
    async fn seed_tutor(db: &Db) {
        db.bootstrap_owner(testing::TUTOR_ID).await.unwrap();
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

    #[tokio::test]
    async fn screens_use_owner_minutes() {
        let (db, path) = open("owner-screens").await;
        // Окно 20:00–21:00: 60 минут помещаются, 90 — нет.
        let config = testing::config().with_behavior(|b| {
            b.day_start = NaiveTime::from_hms_opt(20, 0, 0).unwrap();
        });
        let ivan = student(&db, 1, "Иван").await;
        db.set_student_lesson_minutes(ivan.id, Some(90)).await.unwrap();
        let petr = student(&db, 2, "Пётр").await;
        let day = testing::tomorrow(&config, 20).date();

        // 90 минут не влезают в окно: дней нет; у Пётра (NULL → 60) дни есть.
        let screen = days_screen(&config, &db, Who::Student(ivan.id)).await.unwrap();
        assert_eq!(
            screen.text,
            format!("Иван: в ближайшие {DAYS_AHEAD} дней свободного времени нет")
        );
        let screen = days_screen(&config, &db, Who::Student(petr.id)).await.unwrap();
        assert_eq!(screen.text, "Пётр: выберите день");

        // Экран времён: у Ивана пусто, у Пётра кнопка 20:00.
        let screen = times_screen(&config, &db, Who::Student(ivan.id), day).await.unwrap();
        assert_eq!(
            screen.text,
            format!("Иван: на {} свободного времени уже нет", text::date(day))
        );
        let screen = times_screen(&config, &db, Who::Student(petr.id), day).await.unwrap();
        let times: Vec<String> = screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(data) if data.starts_with("tm:") => {
                    Some(b.text.clone())
                }
                _ => None,
            })
            .collect();
        assert_eq!(times, ["20:00".to_string()]);
        let _ = std::fs::remove_file(&path);
    }

    /// Поддельный Bot API: принимает answerCallbackQuery и editMessageText, записывая
    /// тела запросов в журнал; остальное — ошибка.
    async fn callback_stub(log: Arc<Mutex<Vec<(String, Value)>>>) -> url::Url {
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
            let log = log.clone();
            async move {
                let path = uri.path().to_ascii_lowercase();
                let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if path.ends_with("/answercallbackquery") {
                    log.lock().unwrap().push(("answer".to_string(), value));
                    axum::Json(json!({"ok": true, "result": true})).into_response()
                } else if path.ends_with("/editmessagetext") {
                    log.lock().unwrap().push(("edit".to_string(), value));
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

    /// Нажатие кнопки; `with_message` — редактируемое сообщение у нажатия.
    fn query(user_id: i64, data: &str, with_message: bool) -> CallbackQuery {
        let mut value = json!({
            "id": "q1",
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat_instance": "ci",
            "data": data,
        });
        if with_message {
            value["message"] = json!({
                "message_id": 1, "date": 1, "chat": {"id": user_id, "type": "private"},
            });
        }
        serde_json::from_value(value).unwrap()
    }

    /// Нажатие старой кнопки в групповом сообщении: `q.message` — тот же чат.
    fn group_query(user_id: i64, data: &str) -> CallbackQuery {
        serde_json::from_value(json!({
            "id": "q1",
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat_instance": "ci",
            "data": data,
            "message": {
                "message_id": 1, "date": 1, "chat": {"id": -100, "type": "group"},
            },
        }))
        .unwrap()
    }

    /// Нажатие в личном чате, который принадлежит не отправителю.
    fn foreign_query(user_id: i64, chat_id: i64, data: &str) -> CallbackQuery {
        serde_json::from_value(json!({
            "id": "q1",
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat_instance": "ci",
            "data": data,
            "message": {
                "message_id": 1, "date": 1,
                "chat": {"id": chat_id, "type": "private", "first_name": "Другой"},
            },
        }))
        .unwrap()
    }

    /// Прошедший урок ученика: кончился час назад.
    async fn past_lesson(db: &Db, student: &Student) -> i64 {
        let start = now_utc(&testing::config()) - TimeDelta::hours(2);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(student.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        lessons[0].id
    }

    /// Кнопки из тела editMessageText как пары (текст, callback data).
    fn edited_buttons(body: &Value) -> Vec<(String, String)> {
        body["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|row| row.as_array().unwrap().iter())
            .map(|b| {
                (
                    b["text"].as_str().unwrap().to_string(),
                    b["callback_data"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }

    #[tokio::test]
    async fn parent_press_gets_hint_and_no_action() {
        let (db, path) = open("parent-press").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        testing::parent(&db, 55, "Ольга").await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        on_callback(
            bot,
            query(55, &format!("at:{id}:attended"), false),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 1); // только подсказка, без правки сообщения
        assert_eq!(log[0].0, "answer");
        assert_eq!(log[0].1["text"], PARENT_HINT);
        assert_eq!(db.lesson(id).await.unwrap().unwrap().attendance, None); // действий нет
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_callback_answers_without_editing_or_data() {
        let (db, path) = open("group-callback").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        // Старые кнопки из группового сообщения: и репетитор, и ученик получают
        // только подсказку, сообщение не редактируется и данные кабинета не уходят.
        for user_id in [1, 2] {
            on_callback(
                bot.clone(),
                group_query(user_id, &format!("at:{id}:attended")),
                ctx(&base, &db),
            )
            .await
            .unwrap();
        }
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        for (method, body) in log.iter() {
            assert_eq!(method, "answer");
            assert_eq!(body["text"], CALLBACK_PRIVATE);
        }
        assert_eq!(db.lesson(id).await.unwrap().unwrap().attendance, None);

        drop(log);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_and_foreign_draft_callback_keeps_draft() {
        let (db, path) = open("draft-callback-guard").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        db.start_draft(
            testing::TUTOR_ID,
            id,
            DraftKind::Materials,
            now_utc(&base) + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        let before = db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap();
        assert_eq!(before, Some((id, DraftKind::Materials)));
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        for q in [
            group_query(testing::TUTOR_ID, &format!("mf:{id}")),
            foreign_query(testing::TUTOR_ID, 999, &format!("mf:{id}")),
        ] {
            log.lock().unwrap().clear();
            on_callback(bot.clone(), q, ctx(&base, &db)).await.unwrap();
            let requests = log.lock().unwrap();
            assert_eq!(requests.len(), 1, "{requests:?}");
            assert_eq!(requests[0].0, "answer");
            assert_eq!(requests[0].1["text"], CALLBACK_PRIVATE);
            drop(requests);
            assert_eq!(
                db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap(),
                before
            );
            assert_eq!(db.material_count(id).await.unwrap(), 0);
        }

        db.end_draft(testing::TUTOR_ID).await.unwrap();
        assert!(db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap().is_none());
        for data in [format!("am:{id}"), format!("mz:{id}"), format!("mw:{id}")] {
            for q in [
                group_query(testing::TUTOR_ID, &data),
                foreign_query(testing::TUTOR_ID, 999, &data),
            ] {
                log.lock().unwrap().clear();
                on_callback(bot.clone(), q, ctx(&base, &db)).await.unwrap();
                let requests = log.lock().unwrap();
                assert_eq!(requests.len(), 1, "{data}: {requests:?}");
                assert_eq!(requests[0].0, "answer");
                assert_eq!(requests[0].1["text"], CALLBACK_PRIVATE);
                drop(requests);
                assert!(db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap().is_none());
                assert_eq!(db.material_count(id).await.unwrap(), 0);
            }
        }

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_and_stranger_press_is_refused() {
        let (db, path) = open("foreign-press").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        for user_id in [2, 777] {
            // ученик и посторонний
            on_callback(
                bot.clone(),
                query(user_id, &format!("at:{id}:attended"), false),
                ctx(&base, &db),
            )
            .await
            .unwrap();
        }
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2);
        for (_, body) in log.iter() {
            assert_eq!(body["text"], "Эта кнопка не для вас");
        }
        assert_eq!(db.lesson(id).await.unwrap().unwrap().attendance, None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tutor_press_marks_and_redraws_card() {
        let (db, path) = open("tutor-press").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        // «✅ Был»: отметка в базе, карточка перерисована.
        on_callback(
            bot.clone(),
            query(base.id, &format!("at:{id}:attended"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().attendance,
            Some(Attendance::Attended)
        );
        {
            let log = log.lock().unwrap();
            assert_eq!(log[0].0, "answer");
            assert!(log[0].1.get("text").is_none());
            let edit = log
                .iter()
                .find(|(m, _)| m == "edit")
                .expect("карточка должна быть перерисована");
            assert!(edit.1["text"].as_str().unwrap().contains("✅ Был"));
            let buttons = edited_buttons(&edit.1);
            assert!(buttons.contains(&("❌ Пропустил".to_string(), format!("at:{id}:absent"))));
            assert!(buttons.contains(&("✖ Снять".to_string(), format!("at:{id}:"))));
        }

        // «✖ Снять»: отметка снята, снова обе кнопки.
        on_callback(
            bot,
            query(base.id, &format!("at:{id}:"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(db.lesson(id).await.unwrap().unwrap().attendance, None);
        let log = log.lock().unwrap();
        let edit = log.iter().rev().find(|(m, _)| m == "edit").unwrap();
        let buttons = edited_buttons(&edit.1);
        assert!(buttons.contains(&("✅ Был".to_string(), format!("at:{id}:attended"))));
        assert!(buttons.contains(&("❌ Пропустил".to_string(), format!("at:{id}:absent"))));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tutor_press_opens_duration_input() {
        let (db, path) = open("duration-press").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let start = now_utc(&base) + TimeDelta::days(1);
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
        let id = lessons[0].id;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        on_callback(
            bot,
            query(base.id, &format!("du:{id}"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(
            db.draft(base.id, now_utc(&base)).await.unwrap(),
            Some((id, DraftKind::Duration))
        );
        let log = log.lock().unwrap();
        assert_eq!(log[0].0, "answer");
        let edit = log.iter().find(|(m, _)| m == "edit").unwrap();
        assert!(
            edit.1["text"]
                .as_str()
                .unwrap()
                .contains("Пришлите длительность в минутах, например 90")
        );
        assert!(edited_buttons(&edit.1).contains(&("Готово".to_string(), format!("mf:{id}"))));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tutor_press_sets_due_and_clears_it() {
        let (db, path) = open("tutor-due").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&base),
        )
        .await
        .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        let day = testing::tomorrow(&base, 12).date();

        // «⏰ Срок»: выбор дня.
        on_callback(
            bot.clone(),
            query(base.id, &format!("hu:{id}"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        {
            let log = log.lock().unwrap();
            assert_eq!(log[0].0, "answer");
            assert!(log[0].1.get("text").is_none());
            let edit = log.iter().rev().find(|(m, _)| m == "edit").unwrap();
            assert!(edit.1["text"].as_str().unwrap().contains("выберите день срока"));
            let buttons = edited_buttons(&edit.1);
            assert!(buttons.contains(&(
                text::day_button(day),
                format!("ud:{id}:{}", day.format("%Y%m%d")),
            )));
        }

        // День: выбор времени, есть «23:59».
        on_callback(
            bot.clone(),
            query(base.id, &format!("ud:{id}:{}", day.format("%Y%m%d")), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        {
            let log = log.lock().unwrap();
            let edit = log.iter().rev().find(|(m, _)| m == "edit").unwrap();
            assert!(edit.1["text"].as_str().unwrap().contains("выберите время срока"));
            let buttons = edited_buttons(&edit.1);
            assert!(buttons.contains(&(
                "23:59".to_string(),
                format!("ut:{id}:{}2359", day.format("%Y%m%d")),
            )));
        }

        // Время: срок в базе, карточка со сроком и «Убрать срок».
        on_callback(
            bot.clone(),
            query(base.id, &format!("ut:{id}:{}2359", day.format("%Y%m%d")), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().homework_due,
            Some(day.and_hms_opt(23, 59, 0).unwrap().and_utc())
        );
        {
            let log = log.lock().unwrap();
            let edit = log.iter().rev().find(|(m, _)| m == "edit").unwrap();
            assert!(edit.1["text"].as_str().unwrap().contains("⏰ Срок:"));
            let buttons = edited_buttons(&edit.1);
            assert!(buttons.contains(&("Убрать срок".to_string(), format!("ux:{id}"))));
        }

        // «Убрать срок»: срок снят, карточка «не задан».
        on_callback(
            bot,
            query(base.id, &format!("ux:{id}"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(db.lesson(id).await.unwrap().unwrap().homework_due, None);
        let log = log.lock().unwrap();
        let edit = log.iter().rev().find(|(m, _)| m == "edit").unwrap();
        assert!(edit.1["text"].as_str().unwrap().contains("⏰ Срок: не задан"));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn due_press_is_tutor_only() {
        let (db, path) = open("due-foreign").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        for user_id in [2, 777] {
            // ученик и посторонний
            on_callback(
                bot.clone(),
                query(user_id, &format!("hu:{id}"), false),
                ctx(&base, &db),
            )
            .await
            .unwrap();
        }
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2); // только отказы, без правки сообщения
        for (method, body) in log.iter() {
            assert_eq!(method, "answer");
            assert_eq!(body["text"], "Эта кнопка не для вас");
        }
        assert_eq!(db.lesson(id).await.unwrap().unwrap().homework_due, None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_submit_press_is_refused_for_tutor() {
        let (db, path) = open("board-submit-tutor").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let ivan = student(&db, 2, "Иван").await;
        let id = past_lesson(&db, &ivan).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        on_callback(
            bot,
            query(base.id, &format!("bs:{id}"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();

        let log = log.lock().unwrap();
        // Только отказ: карточка чужого урока не перерисовывается.
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].0, "answer");
        assert_eq!(log[0].1["text"], "Эта кнопка не для вас");
        drop(log);
        assert_eq!(db.submission(id, ivan.id).await.unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invalid_callback_log_omits_callback_data() {
        let (db, path) = open("callback-invalid-log").await;
        let base = Arc::new(config());
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);
        let synthetic = "synthetic-callback-token-8f3a1c2b";
        testing::install_log_capture();

        on_callback(bot, query(1, synthetic, true), ctx(&base, &db))
            .await
            .unwrap();

        let logs = testing::captured_logs();
        assert!(
            logs.iter().any(|line| line.contains("Не удалось разобрать нажатие")),
            "{logs:?}"
        );
        assert!(
            !logs.iter().any(|line| line.contains(synthetic)),
            "{logs:?}"
        );
        let requests = log.lock().unwrap();
        assert!(requests.iter().any(|(method, _)| method == "answer"));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn callback_resolution_error_answers_and_stops() {
        let (db, path) = open("callback-resolution-error").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        // Битая строка настроек: конфиг кабинета не собирается.
        db.save_app_settings(&AppSettings {
            reminder_minutes: String::new(),
            ..base.behavior().to_row()
        })
        .await
        .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        on_callback(bot, query(1, "x", true), ctx(&base, &db))
            .await
            .unwrap();

        {
            let log = log.lock().unwrap();
            // Часики остановлены и сообщение не тронуто.
            assert_eq!(log.len(), 1);
            assert_eq!(log[0].0, "answer");
            assert_eq!(log[0].1["text"], "Что-то пошло не так, попробуйте ещё раз");
        }

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn second_tutor_callback_cannot_touch_a_foreign_lesson() {
        let (db, path) = open("two-tutor-callback").await;
        seed_tutor(&db).await;
        db.exec_test_sql(
            "INSERT INTO users (id, name) VALUES (2, 'Второй');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Второй', 'active', '2026-12-10 10:00:00', '2026-12-10 10:00:00')",
        )
        .await
        .unwrap();
        let base = Arc::new(config());
        let ivan = student(&db.scoped(1), 10, "Иван").await;
        let id = past_lesson(&db.scoped(1), &ivan).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(callback_stub(log.clone()).await);

        on_callback(
            bot,
            query(2, &format!("at:{id}:attended"), true),
            ctx(&base, &db),
        )
        .await
        .unwrap();

        let log = log.lock().unwrap();
        // Репетитору сначала отвечают на нажатие, затем показывают отказ.
        assert!(log.iter().any(|(method, _)| method == "answer"));
        let edited = log
            .iter()
            .find(|(method, _)| method == "edit")
            .expect("карточка урока должна быть перерисована");
        assert_eq!(edited.1["text"], "Урок не найден");
        drop(log);
        assert_eq!(
            db.scoped(1).lesson(id).await.unwrap().unwrap().attendance,
            None
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
