//! Запись урока кнопками: ученик → день → время → повтор → подтверждение.
//!
//! Всё состояние диалога лежит в `callback_data` нажатой кнопки, а не в памяти бота,
//! поэтому кнопки старого сообщения работают и после перезапуска.

use super::keyboards::{button, menu, none};
use super::lessons;
use super::materials;
use super::reschedule;
use super::role::Role;
use crate::callback::Action;
use crate::config::Config;
use crate::db::{Booking, Db, UtcInterval};
use crate::models::{Student, Who};
use crate::schedule::{Interval, SeriesCheck, busy_on, check_series, free_slots, weekly_series};
use crate::{notify, text};
use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Utc};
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

    // Все права здесь: репетитор может всё, ученик только «не смогу прийти»
    // и посмотреть материалы (что урок его, проверяют `cant_come` и `materials::show`),
    // остальные ничего.
    match (role, action) {
        // Материалы приходят новыми сообщениями, а нажатое остаётся как было.
        (Role::Tutor, Action::ShowMaterials { lesson_id }) => {
            let reply = materials::show(&bot, &db, config.id, None, lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action))).await;
            Ok(())
        }
        (Role::Student(student), Action::ShowMaterials { lesson_id }) => {
            let user_id = student.user_id;
            let reply = materials::show(&bot, &db, user_id, Some(&student), lesson_id).await;
            answer(&bot, &q, Some(reply_or_log(reply, action))).await;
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
            answer(&bot, &q, Some(reply_or_log(reply, action))).await;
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
fn reply_or_log(reply: Result<&'static str>, action: Action) -> &'static str {
    reply.unwrap_or_else(|err| {
        log::error!("Не удалось обработать нажатие {action}: {err:#}");
        "Что-то пошло не так, попробуйте ещё раз"
    })
}

/// Экран, которым репетитор заменит сообщение с нажатой кнопкой.
async fn tutor_screen(bot: &Bot, config: &Config, db: &Db, action: Action) -> Result<Screen> {
    match action {
        Action::AddLesson => students_screen(db).await,
        Action::PickStudent { student_id } => days_screen(config, db, student_id).await,
        Action::PickDay { student_id, date } => times_screen(config, db, student_id, date).await,
        Action::PickTime { student_id, start } => {
            repeat_screen(config, db, student_id, start).await
        }
        Action::PickRepeat {
            student_id,
            start,
            weeks,
        } => confirm_screen(config, db, student_id, start, weeks, None).await,
        Action::ConfirmSeries {
            student_id,
            start,
            weeks,
            skip_taken,
        } => save(bot, config, db, student_id, start, weeks, skip_taken).await,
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
        // Кнопка ученика: у репетитора её быть не должно.
        Action::CantCome { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
        Action::AttachMaterials { lesson_id } => {
            materials::attach_screen(config, db, lesson_id, None).await
        }
        Action::MaterialsDone { lesson_id } => materials::done(config, db, lesson_id).await,
        Action::ClearMaterials { lesson_id } => materials::clear(config, db, lesson_id).await,
        // Обрабатывается в `on_callback` без смены экрана.
        Action::ShowMaterials { lesson_id } => lessons::lesson_screen(config, db, lesson_id).await,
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

/// Первый экран `/add`.
pub async fn students_screen(db: &Db) -> Result<Screen> {
    let students = db.active_students().await?;
    if students.is_empty() {
        return Ok(Screen::notice(
            "Учеников пока нет. Добавьте ученика: /addstudent",
            None,
        ));
    }
    let buttons = students
        .into_iter()
        .map(|s| button(s.name, Action::PickStudent { student_id: s.id }))
        .collect();
    Ok(Screen::new("Кого записать?", menu(buttons, 2, None)))
}

/// Ближайшие дни, где есть хоть одно свободное время.
async fn days_screen(config: &Config, db: &Db, student_id: i64) -> Result<Screen> {
    let Some(student) = active_student(db, student_id).await? else {
        return Ok(student_gone());
    };
    let now = config.now().naive_local();
    let today = now.date();
    let days: Vec<NaiveDate> = today.iter_days().take(DAYS_AHEAD as usize).collect();
    let busy = local_busy(
        config,
        db,
        today.and_time(NaiveTime::MIN),
        today.and_time(NaiveTime::MIN) + TimeDelta::days(DAYS_AHEAD as i64),
    )
    .await?;

    let back = Some(Action::AddLesson);
    let buttons: Vec<_> = days
        .into_iter()
        .filter(|&day| !day_free_slots(config, config.lesson_minutes, day, &busy, now).is_empty())
        .map(|date| button(text::day_button(date), Action::PickDay { student_id, date }))
        .collect();
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!(
                "{}: в ближайшие {DAYS_AHEAD} дней свободного времени нет",
                student.name
            ),
            back,
        ));
    }
    Ok(Screen::new(
        format!("{}: выберите день", student.name),
        menu(buttons, 3, back),
    ))
}

async fn times_screen(
    config: &Config,
    db: &Db,
    student_id: i64,
    date: NaiveDate,
) -> Result<Screen> {
    let Some(student) = active_student(db, student_id).await? else {
        return Ok(student_gone());
    };
    let now = config.now().naive_local();
    let busy = local_busy(
        config,
        db,
        date.and_time(NaiveTime::MIN),
        date.and_time(NaiveTime::MIN) + TimeDelta::days(1),
    )
    .await?;

    let back = Some(Action::PickStudent { student_id });
    let buttons: Vec<_> = day_free_slots(config, config.lesson_minutes, date, &busy, now)
        .into_iter()
        .map(|slot| {
            let start = date.and_time(slot);
            button(text::time(start), Action::PickTime { student_id, start })
        })
        .collect();
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!(
                "{}: на {} свободного времени уже нет",
                student.name,
                text::date(date)
            ),
            back,
        ));
    }
    Ok(Screen::new(
        format!(
            "{}, {}: выберите время",
            student.name,
            text::day_button(date)
        ),
        menu(buttons, 4, back),
    ))
}

async fn repeat_screen(
    config: &Config,
    db: &Db,
    student_id: i64,
    start: NaiveDateTime,
) -> Result<Screen> {
    let Some(student) = active_student(db, student_id).await? else {
        return Ok(student_gone());
    };
    let back = Some(Action::PickDay {
        student_id,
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
            button(
                label,
                Action::PickRepeat {
                    student_id,
                    start,
                    weeks,
                },
            )
        })
        .collect();
    Ok(Screen::new(
        format!("{}, {}. Повторять?", student.name, text::moment(start)),
        menu(buttons, 2, back),
    ))
}

/// Экран подтверждения. `warning` — почему он показан снова вместо сохранения.
async fn confirm_screen(
    config: &Config,
    db: &Db,
    student_id: i64,
    start: NaiveDateTime,
    weeks: u32,
    warning: Option<&str>,
) -> Result<Screen> {
    let (student, starts, check) = match prepare(config, db, student_id, start, weeks).await? {
        Ok(prepared) => prepared,
        Err(screen) => return Ok(screen),
    };
    let back = Some(Action::PickTime { student_id, start });

    let mut lines = Vec::new();
    if let Some(warning) = warning {
        lines.push(warning.to_string());
    }
    lines.push(format!(
        "{}: {}",
        student.name,
        text::lessons_summary(&starts, &[])
    ));

    let mut buttons = Vec::new();
    if check.taken.is_empty() {
        lines.push("Создать?".to_string());
        buttons.push(button(
            "Создать",
            Action::ConfirmSeries {
                student_id,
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
                student_id,
                start,
                weeks,
                skip_taken: true,
            },
        ));
    }
    Ok(Screen::new(lines.join("\n"), menu(buttons, 1, back)))
}

/// Сохраняет уроки и уведомляет ученика. Всё проверяется заново: кнопка могла
/// пролежать долго, а её данные мог подделать клиент.
async fn save(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student_id: i64,
    start: NaiveDateTime,
    weeks: u32,
    skip_taken: bool,
) -> Result<Screen> {
    let (student, _, check) = match prepare(config, db, student_id, start, weeks).await? {
        Ok(prepared) => prepared,
        Err(screen) => return Ok(screen),
    };
    let changed = "Пока вы выбирали, часть времени заняли";
    if check.free.is_empty() || (!check.taken.is_empty() && !skip_taken) {
        return confirm_screen(config, db, student_id, start, weeks, Some(changed)).await;
    }

    let Some(lessons) = to_utc_lessons(config, &check.free) else {
        let back = Some(Action::PickTime { student_id, start });
        return Ok(Screen::notice(
            "Такого времени нет из-за перевода часов",
            back,
        ));
    };
    match db.add_lessons(Who::Student(student.id), &lessons).await? {
        Booking::Conflicts(_) => {
            confirm_screen(config, db, student_id, start, weeks, Some(changed)).await
        }
        Booking::Added(lessons) => {
            let summary = text::lessons_summary(&check.free, &check.taken);
            let notice = match check.free.len() {
                1 => format!("Вам назначен урок: {summary}"),
                _ => format!("Вам назначены уроки: {summary}"),
            };
            let mut done = match check.free.len() {
                1 => format!("Урок добавлен. {}: {summary}", student.name),
                _ => format!("Уроки добавлены. {}: {summary}", student.name),
            };
            if !notify::send(bot, student.user_id, notice).await {
                done.push_str("\nУченику сообщение не доставлено");
            }
            // Материалы удобно прикрепить сразу, к первому уроку серии; к остальным —
            // из карточки урока.
            let keyboard = match lessons.first() {
                Some(first) => InlineKeyboardMarkup::new([vec![button(
                    "📎 Материалы к первому уроку",
                    Action::AttachMaterials {
                        lesson_id: first.id,
                    },
                )]]),
                None => none(),
            };
            Ok(Screen::new(done, keyboard))
        }
    }
}

/// Общие проверки подтверждения и сохранения: ученик на месте, время не прошло,
/// серия допустимой длины. Возвращает ученика, все начала серии и их разбивку
/// на свободные и занятые, а в `Err` — экран с отказом.
async fn prepare(
    config: &Config,
    db: &Db,
    student_id: i64,
    start: NaiveDateTime,
    weeks: u32,
) -> Result<Result<(Student, Vec<NaiveDateTime>, SeriesCheck), Screen>> {
    let Some(student) = active_student(db, student_id).await? else {
        return Ok(Err(student_gone()));
    };
    let back = Some(Action::PickTime { student_id, start });
    if start < config.now().naive_local() {
        return Ok(Err(Screen::notice("Это время уже прошло", back)));
    }
    let starts: Vec<_> = match weekly_series(start, weeks) {
        Ok(series) => series.collect(),
        Err(err) => {
            return Ok(Err(Screen::notice(
                format!("Серия не длиннее {} недель", err.max),
                back,
            )));
        }
    };
    let (Some(&first), Some(&last)) = (starts.first(), starts.last()) else {
        return Ok(Err(Screen::notice("Нечего создавать", back)));
    };
    let lesson = config.lesson();
    let busy = local_busy(config, db, first, last + lesson).await?;
    let check = check_series(starts.iter().copied(), lesson, &busy);
    Ok(Ok((student, starts, check)))
}

async fn active_student(db: &Db, student_id: i64) -> Result<Option<Student>> {
    Ok(db.student_by_id(student_id).await?.filter(|s| s.active))
}

fn student_gone() -> Screen {
    Screen::notice("Ученика нет в списке", Some(Action::AddLesson))
}

/// Свободные начала уроков длиной `lesson_minutes` в день `day` по местному времени репетитора.
pub(super) fn day_free_slots(
    config: &Config,
    lesson_minutes: u64,
    day: NaiveDate,
    busy: &[Interval<NaiveDateTime>],
    now: NaiveDateTime,
) -> Vec<NaiveTime> {
    if day < now.date() {
        return Vec::new();
    }
    let now = (day == now.date()).then(|| now.time());
    free_slots(
        config.day_start,
        config.day_end,
        config.step_minutes,
        lesson_minutes,
        &busy_on(day, config.day_end, busy),
        now,
    )
}

/// Занятые интервалы между местными `from` и `to`, в местном времени.
async fn local_busy(
    config: &Config,
    db: &Db,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> Result<Vec<Interval<NaiveDateTime>>> {
    let busy = local_busy_lessons(config, db, from, to).await?;
    Ok(busy.into_iter().map(|(_, time)| time).collect())
}

/// Как `local_busy`, но вместе с id уроков.
pub(super) async fn local_busy_lessons(
    config: &Config,
    db: &Db,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> Result<Vec<(i64, Interval<NaiveDateTime>)>> {
    // Границы местные, а база в UTC. Пояс сдвигает время меньше чем на сутки, поэтому
    // запас в день с каждой стороны покрывает любой пояс, а лишние уроки ничему не мешают.
    let busy = db
        .busy_lessons(
            from.and_utc() - TimeDelta::days(1),
            to.and_utc() + TimeDelta::days(1),
        )
        .await?;
    Ok(busy
        .into_iter()
        .map(|b| {
            let time = Interval::new(config.local(b.time.start), config.local(b.time.end));
            (b.lesson_id, time)
        })
        .collect())
}

/// Местные начала уроков в интервалы UTC для базы, каждый урок отдельно: так урок
/// серии остаётся в 17:00 по местному и после перевода часов. `None`, если какого-то
/// времени не бывает (его съел перевод часов вперёд).
fn to_utc_lessons(config: &Config, starts: &[NaiveDateTime]) -> Option<Vec<UtcInterval>> {
    starts
        .iter()
        .map(|&start| to_utc(config, Interval::new(start, start + config.lesson())))
        .collect()
}

/// Местный интервал в UTC; `None`, если такого местного времени не бывает.
pub(super) fn to_utc(config: &Config, local: Interval<NaiveDateTime>) -> Option<UtcInterval> {
    let utc = |at: NaiveDateTime| {
        let at = config.timezone.from_local_datetime(&at).earliest()?;
        Some(at.with_timezone(&Utc))
    };
    Some(Interval::new(utc(local.start)?, utc(local.end)?))
}
