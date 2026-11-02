//! Перенос урока: только этот урок или этот и следующие уроки серии → день → время →
//! подтверждение. Как и в `flow`, всё состояние лежит в `callback_data`, а урок каждый
//! раз перечитывается из базы.
//!
//! Правила переноса и выхода из серии — в `service::moving`.

use super::flow::{DAYS_AHEAD, Screen};
use super::keyboards::{button, menu};
use super::lessons::{back_to_lesson, lesson_gone};
use crate::callback::{Action, DayTime};
use crate::config::Config;
use crate::db::{Db, Moving};
use crate::schedule::week_start;
use crate::service::{Refusal, moving};
use crate::{notify, text};
use anyhow::Result;
use chrono::{Datelike, NaiveDate, NaiveDateTime, TimeDelta};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Начало переноса: у урока серии спрашиваем, переносить ли следующие.
pub async fn start_screen(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let target = match moving::target(config, db, lesson_id, false).await? {
        Ok(target) => target,
        Err(refusal) => return Ok(refused(lesson_id, None, refusal)),
    };
    if target.lesson.series_id.is_none() {
        return days_screen(config, db, lesson_id, false).await;
    }
    let buttons = vec![
        button(
            "Только этот",
            Action::MovePickDay {
                lesson_id,
                whole_series: false,
            },
        ),
        button(
            "Этот и следующие",
            Action::MovePickDay {
                lesson_id,
                whole_series: true,
            },
        ),
    ];
    Ok(Screen::new(
        format!(
            "{}, {}. Перенести только этот урок или этот и все следующие уроки серии?",
            target.lesson.title,
            text::moment(target.start(config))
        ),
        menu(buttons, 1, Some(Action::OpenLesson { lesson_id })),
    ))
}

/// Ближайшие дни, куда выбранный урок можно перенести.
pub async fn days_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Screen> {
    let now = config.now().naive_local();
    let (target, days) = match moving::free_days(
        config,
        db,
        lesson_id,
        whole_series,
        now.date(),
        DAYS_AHEAD as u32,
    )
    .await?
    {
        Ok(found) => found,
        Err(refusal) => return Ok(refused(lesson_id, None, refusal)),
    };
    let back = Some(match target.lesson.series_id {
        Some(_) => Action::MoveLesson { lesson_id },
        None => Action::OpenLesson { lesson_id },
    });
    let buttons: Vec<_> = days
        .into_iter()
        .map(|(date, _)| {
            button(
                text::day_button(date),
                Action::MovePickTime {
                    lesson_id,
                    whole_series,
                    date,
                },
            )
        })
        .collect();
    let lesson = &target.lesson;
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!(
                "{}: в ближайшие {DAYS_AHEAD} дней свободного времени нет",
                lesson.title
            ),
            back,
        ));
    }
    let mut question = format!(
        "{}, {}. На какой день перенести?",
        lesson.title,
        text::moment(target.start(config))
    );
    if target.whole_series {
        question.push_str(" Следующие уроки серии сдвинутся так же.");
    }
    Ok(Screen::new(question, menu(buttons, 3, back)))
}

/// Свободное время в выбранный день.
pub async fn times_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    date: NaiveDate,
) -> Result<Screen> {
    let (target, days) =
        match moving::free_days(config, db, lesson_id, whole_series, date, 1).await? {
            Ok(found) => found,
            Err(refusal) => return Ok(refused(lesson_id, None, refusal)),
        };
    let back = Some(Action::MovePickDay {
        lesson_id,
        whole_series,
    });
    let buttons: Vec<_> = days
        .into_iter()
        .flat_map(|(_, starts)| starts)
        .map(|start| {
            button(
                text::time(start),
                Action::MoveConfirm {
                    lesson_id,
                    whole_series,
                    start,
                },
            )
        })
        .collect();
    if buttons.is_empty() {
        return Ok(Screen::notice(
            format!("На {} свободного времени нет", text::date(date)),
            back,
        ));
    }
    Ok(Screen::new(
        format!(
            "{}, {} → {}: выберите время",
            target.lesson.title,
            text::short_moment(target.start(config)),
            text::day_button(date)
        ),
        menu(buttons, 4, back),
    ))
}

/// Экран подтверждения со старым и новым временем. `warning` — почему он показан
/// снова вместо сохранения.
pub async fn confirm_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    start: NaiveDateTime,
    warning: Option<&str>,
) -> Result<Screen> {
    let prepared = match moving::prepare(config, db, lesson_id, whole_series, start).await? {
        Ok(prepared) => prepared,
        Err(refusal) => {
            let back = pick_time(lesson_id, whole_series, start);
            return Ok(refused(lesson_id, back, refusal));
        }
    };
    let back = pick_time(lesson_id, whole_series, start);

    let mut lines = Vec::new();
    if let Some(warning) = warning {
        lines.push(warning.to_string());
    }
    lines.push(format!(
        "{}: {}",
        prepared.target.lesson.title,
        prepared.summary()
    ));
    let (check, moves) = (&prepared.check, &prepared.moves);

    let reschedule = |skip_taken| Action::Reschedule {
        lesson_id,
        whole_series,
        start,
        skip_taken,
    };
    let mut buttons = Vec::new();
    if check.taken.is_empty() {
        lines.push("Перенести?".to_string());
        buttons.push(button("Перенести", reschedule(false)));
    } else if check.free.is_empty() {
        lines.push("Это время занято".to_string());
    } else {
        let taken: Vec<_> = check.taken.iter().map(|m| m.to.start).collect();
        lines.push(format!("Заняты: {}", text::dates(&taken)));
        lines.push(format!(
            "Свободны {} из {}, остальные останутся на прежнем времени",
            check.free.len(),
            moves.len()
        ));
        buttons.push(button("Перенести только свободные", reschedule(true)));
    }
    Ok(Screen::new(lines.join("\n"), menu(buttons, 1, back)))
}

/// Переносит уроки через `service::moving::commit` и показывает итог с кнопкой отмены.
pub async fn save(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    start: NaiveDateTime,
    skip_taken: bool,
) -> Result<Screen> {
    let moved =
        match moving::commit(bot, config, db, lesson_id, whole_series, start, skip_taken).await? {
            Ok(moved) => moved,
            Err(Refusal::Changed) => {
                let changed = Refusal::Changed.text();
                return confirm_screen(config, db, lesson_id, whole_series, start, Some(&changed))
                    .await;
            }
            Err(refusal) => {
                let back = pick_time(lesson_id, whole_series, start);
                return Ok(refused(lesson_id, back, refusal));
            }
        };
    // Опора отмены — первый перенесённый урок. Выбранный мог остаться на месте,
    // если его новое время было занято, а от первого перенесённого `target`
    // при отмене найдёт ровно перенесённые уроки серии.
    let first = moved.check.free[0];
    let until = config.now().naive_local() + TimeDelta::minutes(UNDO_MINUTES);
    let undo = Action::UndoMove {
        lesson_id: first.lesson_id,
        back_to: first.from.start,
        until: DayTime {
            day: until.day(),
            time: until.time(),
        },
        series_id: match moved.target.whole_series {
            true => None,
            false => moved.target.lesson.series_id,
        },
    };
    let undo = button(format!("↶ Отменить перенос ({UNDO_MINUTES} мин)"), undo);
    Ok(Screen::new(
        moved.done_text(),
        done_keyboard(first.lesson_id, first.to.start, Some(undo)),
    ))
}

/// Сколько минут после переноса работает кнопка «отменить перенос».
const UNDO_MINUTES: i64 = 5;

/// Возвращает урок (или перенесённые уроки серии) на прежнее время.
///
/// Это тот же перенос, только назад, поэтому проверки те же: время не прошло
/// и не занято, а повторное нажатие не сдвинет уроки второй раз. Уроки серии,
/// оставшиеся при переносе на месте, остаются разовыми: их id в кнопку не влезают.
pub async fn undo(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    back_to: NaiveDateTime,
    until: DayTime,
    series_id: Option<i64>,
) -> Result<Screen> {
    if !undo_open(config.now().naive_local(), until) {
        return Ok(back_to_lesson(
            "Отменить перенос уже нельзя, перенесите урок заново",
            lesson_id,
        ));
    }
    // Отдельно перенесённый урок помнит свою серию в кнопке. Без неё урок либо
    // переносили вместе с серией, и тогда назад едут все её следующие уроки,
    // либо он разовый, и `target` сам сведёт перенос к одному уроку.
    let whole_series = series_id.is_none();
    let prepared = match moving::prepare(config, db, lesson_id, whole_series, back_to).await? {
        Ok(prepared) => prepared,
        Err(refusal) => {
            let back = pick_time(lesson_id, whole_series, back_to);
            return Ok(refused(lesson_id, back, refusal));
        }
    };
    let (target, check) = (&prepared.target, &prepared.check);
    let taken = "Прежнее время уже занято, перенос не отменить";
    if !check.taken.is_empty() {
        return Ok(back_to_lesson(taken, lesson_id));
    }
    // Урок, перенесённый отдельно, возвращается в свою серию.
    let regroup: Vec<_> = match series_id {
        Some(series_id) if !target.whole_series => vec![(lesson_id, Some(series_id))],
        _ => Vec::new(),
    };
    let moved = match moving::write(config, db, target, &check.free, &regroup).await? {
        Ok(moved) => moved,
        Err(refusal) => {
            let back = Some(Action::OpenLesson { lesson_id });
            return Ok(refused(lesson_id, back, refusal));
        }
    };
    match moved {
        Moving::Conflicts(_) => Ok(back_to_lesson(taken, lesson_id)),
        Moving::Stale => Ok(back_to_lesson("Урок уже перенесён или отменён", lesson_id)),
        Moving::Moved => {
            let first = check.free[0];
            let name = &target.lesson.title;
            let summary = if target.whole_series && target.lessons.len() > 1 {
                format!(
                    "занятия снова {} в {}, начиная с {}",
                    text::every_weekday(first.to.start.weekday()),
                    text::time(first.to.start),
                    text::date(first.to.start.date())
                )
            } else {
                text::lesson_move(first.from.start, first.to.start)
            };
            let mut done = format!("Перенос отменён. {name}: {summary}");
            let recipients = db.lesson_recipients(lesson_id).await?;
            if !notify::send_all(bot, &recipients, &format!("Перенос отменён: {summary}")).await
            {
                done.push_str("\nУченику сообщение не доставлено");
            }
            Ok(Screen::new(
                done,
                done_keyboard(lesson_id, first.to.start, None),
            ))
        }
    }
}

/// Открыта ли ещё отмена переноса. У `until` нет месяца и года, поэтому срок ищем
/// сегодня или завтра (перенос в 23:58 даёт срок 00:03 следующего дня) и считаем
/// открытым, только если до него не больше `UNDO_MINUTES`.
///
/// Без месяца кнопка снова «откроется» ровно через месяц в те же минуты. Это цена
/// 64 байт, и вреда почти нет: к тому времени прежнее время урока обычно в прошлом,
/// и `prepare` откажет «это время уже прошло».
fn undo_open(now: NaiveDateTime, until: DayTime) -> bool {
    let window = TimeDelta::minutes(UNDO_MINUTES);
    [Some(now.date()), now.date().succ_opt()]
        .into_iter()
        .flatten()
        .filter(|day| day.day() == until.day)
        .map(|day| day.and_time(until.time))
        .any(|deadline| now <= deadline && deadline - now <= window)
}

/// Кнопки итога: урок, неделя с его новым временем и, если есть, отмена.
fn done_keyboard(
    lesson_id: i64,
    start: NaiveDateTime,
    undo: Option<InlineKeyboardButton>,
) -> InlineKeyboardMarkup {
    let monday = week_start(start.date());
    let mut rows: Vec<_> = undo.into_iter().map(|undo| vec![undo]).collect();
    rows.push(vec![button(
        "Открыть урок",
        Action::OpenLesson { lesson_id },
    )]);
    rows.push(vec![button("« К неделе", Action::Week { monday })]);
    InlineKeyboardMarkup::new(rows)
}

/// Экран отказа: урока нет — «не найден», урок не изменить — к уроку,
/// остальное — уведомление с возвратом на `back`.
fn refused(lesson_id: i64, back: Option<Action>, refusal: Refusal) -> Screen {
    match refusal {
        Refusal::NotFound(_) => lesson_gone(),
        Refusal::Locked(text) => back_to_lesson(text, lesson_id),
        other => Screen::notice(other.text(), back),
    }
}

/// Возврат к выбору времени в день `start`.
fn pick_time(lesson_id: i64, whole_series: bool, start: NaiveDateTime) -> Option<Action> {
    Some(Action::MovePickTime {
        lesson_id,
        whole_series,
        date: start.date(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveTime;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    /// Срок «ДД ЧЧ:ММ».
    fn until(s: &str) -> DayTime {
        let (day, time) = s.split_once(' ').unwrap();
        DayTime {
            day: day.parse().unwrap(),
            time: NaiveTime::parse_from_str(time, "%H:%M").unwrap(),
        }
    }

    #[test]
    fn undo_works_for_a_few_minutes() {
        // Перенос в 17:00, срок 17:05.
        assert!(undo_open(dt("2026-11-03 17:00"), until("03 17:05")));
        assert!(undo_open(dt("2026-11-03 17:05"), until("03 17:05")));
        assert!(!undo_open(dt("2026-11-03 17:06"), until("03 17:05")));
        // Через сутки или неделю тот же час уже не считается.
        assert!(!undo_open(dt("2026-11-04 17:00"), until("03 17:05")));
        assert!(!undo_open(dt("2026-11-10 17:00"), until("03 17:05")));
    }

    #[test]
    fn undo_deadline_crosses_midnight() {
        // Перенос в 23:58, срок 00:03 следующего дня.
        assert!(undo_open(dt("2026-11-03 23:58"), until("04 00:03")));
        assert!(undo_open(dt("2026-11-04 00:02"), until("04 00:03")));
        assert!(!undo_open(dt("2026-11-04 00:04"), until("04 00:03")));
        // И через границу месяца.
        assert!(undo_open(dt("2026-11-30 23:58"), until("01 00:03")));
    }
}
