//! Перенос урока: только этот урок или этот и следующие уроки серии → день → время →
//! подтверждение. Как и в `flow`, всё состояние лежит в `callback_data`, а урок каждый
//! раз перечитывается из базы.
//!
//! Урок, перенесённый отдельно от серии, из неё выходит (`series_id` становится `NULL`)
//! и дальше живёт как разовый. Останься он в серии, следующий перенос всей серии
//! сдвинул бы его на ту же разницу, и он уехал бы туда, где его никто не ждёт.
//! Для репетитора это читается просто: «эту неделю перенесли, остальные по-прежнему
//! по вторникам». По той же причине из серии выходят уроки, которые при переносе серии
//! остались на старом месте, потому что их новое время занято: ритм серии они уже
//! не держат.

use super::flow::{DAYS_AHEAD, Screen};
use super::keyboards::{button, menu};
use super::lessons::{back_to_lesson, lesson_gone, locked};
use crate::callback::{Action, DayTime};
use crate::config::Config;
use crate::db::{Db, LessonMove, Moving};
use crate::models::LessonDetails;
use crate::schedule::{Interval, Move, MoveCheck, check_moves, shift_lessons, week_start};
use crate::{notify, service, text};
use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};
use std::collections::{HashMap, HashSet};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Что переносится: выбранный урок и, если переносится серия, все её следующие уроки.
struct Target {
    lesson: LessonDetails,
    /// Переносимые уроки по времени начала, выбранный первым.
    lessons: Vec<LessonDetails>,
    /// Переносится серия. У разового урока всегда `false`, что бы ни пришло в кнопке.
    whole_series: bool,
}

impl Target {
    fn ids(&self) -> HashSet<i64> {
        self.lessons.iter().map(|l| l.id).collect()
    }

    /// Текущее начало выбранного урока по местному времени.
    fn start(&self, config: &Config) -> NaiveDateTime {
        config.local(self.lesson.starts_at)
    }

    /// Длина выбранного урока: при переносе она сохраняется.
    fn minutes(&self) -> u64 {
        // База не даёт записать урок с концом раньше начала.
        (self.lesson.ends_at - self.lesson.starts_at)
            .num_minutes()
            .try_into()
            .unwrap_or(0)
    }

    /// Переносимые уроки в местном времени, как их ждёт `shift_lessons`.
    fn local(&self, config: &Config) -> Vec<(i64, Interval<NaiveDateTime>)> {
        self.lessons
            .iter()
            .map(|l| {
                let time = Interval::new(config.local(l.starts_at), config.local(l.ends_at));
                (l.id, time)
            })
            .collect()
    }
}

/// Перечитывает урок и собирает, что переносится. В `Err` — экран с отказом.
async fn target(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Result<Target, Screen>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(lesson_gone()));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(back_to_lesson(reason, lesson_id)));
    }
    // Серия переносится с выбранного урока: прошедшие уроки уже были, их не трогаем.
    let (lessons, whole_series) = match lesson.series_id {
        Some(series_id) if whole_series => (
            db.series_lessons_from(series_id, lesson.starts_at).await?,
            true,
        ),
        _ => (vec![lesson.clone()], false),
    };
    Ok(Ok(Target {
        lesson,
        lessons,
        whole_series,
    }))
}

/// Начало переноса: у урока серии спрашиваем, переносить ли следующие.
pub async fn start_screen(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let target = match target(config, db, lesson_id, false).await? {
        Ok(target) => target,
        Err(screen) => return Ok(screen),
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
    let target = match target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(screen) => return Ok(screen),
    };
    let now = config.now().naive_local();
    let today = now.date().and_time(NaiveTime::MIN);
    let busy = others_busy(
        config,
        db,
        &target,
        today,
        today + TimeDelta::days(DAYS_AHEAD as i64),
    )
    .await?;

    let back = Some(match target.lesson.series_id {
        Some(_) => Action::MoveLesson { lesson_id },
        None => Action::OpenLesson { lesson_id },
    });
    let buttons: Vec<_> = now
        .date()
        .iter_days()
        .take(DAYS_AHEAD as usize)
        .filter(|&day| !free_starts(config, &target, day, &busy, now).is_empty())
        .map(|date| {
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
    let target = match target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(screen) => return Ok(screen),
    };
    let now = config.now().naive_local();
    let day = date.and_time(NaiveTime::MIN);
    let busy = others_busy(config, db, &target, day, day + TimeDelta::days(1)).await?;

    let back = Some(Action::MovePickDay {
        lesson_id,
        whole_series,
    });
    let buttons: Vec<_> = free_starts(config, &target, date, &busy, now)
        .into_iter()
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
    let (target, moves, check) = match prepare(config, db, lesson_id, whole_series, start).await? {
        Ok(prepared) => prepared,
        Err(screen) => return Ok(screen),
    };
    let back = Some(Action::MovePickTime {
        lesson_id,
        whole_series,
        date: start.date(),
    });

    let mut lines = Vec::new();
    if let Some(warning) = warning {
        lines.push(warning.to_string());
    }
    let first = moves[0];
    lines.push(if target.whole_series && moves.len() > 1 {
        format!(
            "{}: {} {}",
            target.lesson.title,
            text::count(moves.len(), ["урок", "урока", "уроков"]),
            text::series_move(first.from.start, first.to.start, &[])
        )
    } else {
        format!(
            "{}: {}",
            target.lesson.title,
            text::lesson_move(first.from.start, first.to.start)
        )
    });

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

/// Переносит уроки и уведомляет ученика. Всё проверяется заново, а повторное нажатие
/// ловит оптимистическая блокировка в `Db::move_lessons`.
pub async fn save(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    start: NaiveDateTime,
    skip_taken: bool,
) -> Result<Screen> {
    let (target, _, check) = match prepare(config, db, lesson_id, whole_series, start).await? {
        Ok(prepared) => prepared,
        Err(screen) => return Ok(screen),
    };
    let changed = "Пока вы выбирали, часть времени заняли";
    if check.free.is_empty() || (!check.taken.is_empty() && !skip_taken) {
        return confirm_screen(config, db, lesson_id, whole_series, start, Some(changed)).await;
    }

    let regroup: Vec<_> = if target.whole_series {
        check.taken.iter().map(|m| (m.lesson_id, None)).collect()
    } else if target.lesson.series_id.is_some() {
        vec![(target.lesson.id, None)]
    } else {
        Vec::new()
    };
    let back = Some(Action::MovePickTime {
        lesson_id,
        whole_series,
        date: start.date(),
    });
    let moved = match write(config, db, &target, &check.free, &regroup, back).await? {
        Ok(moved) => moved,
        Err(screen) => return Ok(screen),
    };
    match moved {
        Moving::Conflicts(_) => {
            confirm_screen(config, db, lesson_id, whole_series, start, Some(changed)).await
        }
        Moving::Stale => Ok(back_to_lesson("Урок уже перенесён или отменён", lesson_id)),
        Moving::Moved => {
            // Опора отмены — первый перенесённый урок. Выбранный мог остаться на месте,
            // если его новое время было занято, а от первого перенесённого `target`
            // при отмене найдёт ровно перенесённые уроки серии.
            let first = check.free[0];
            let name = &target.lesson.title;
            let (mut done, notice) = if target.whole_series && target.lessons.len() > 1 {
                let skipped: Vec<_> = check.taken.iter().map(|m| m.from.start).collect();
                let summary = text::series_move(first.from.start, first.to.start, &skipped);
                (
                    format!("Уроки перенесены. {name}: {summary}"),
                    format!("Занятия переносятся {summary}"),
                )
            } else {
                let summary = text::lesson_move(first.from.start, first.to.start);
                (
                    format!("Урок перенесён. {name}: {summary}"),
                    format!("Урок перенесён: {summary}"),
                )
            };
            let recipients = db.lesson_recipients(target.lesson.id).await?;
            if !notify::send_all(bot, &recipients, &notice).await {
                done.push_str("\nУченику сообщение не доставлено");
            }
            let until = config.now().naive_local() + TimeDelta::minutes(UNDO_MINUTES);
            let undo = Action::UndoMove {
                lesson_id: first.lesson_id,
                back_to: first.from.start,
                until: DayTime {
                    day: until.day(),
                    time: until.time(),
                },
                series_id: match target.whole_series {
                    true => None,
                    false => target.lesson.series_id,
                },
            };
            let undo = button(format!("↶ Отменить перенос ({UNDO_MINUTES} мин)"), undo);
            Ok(Screen::new(
                done,
                done_keyboard(first.lesson_id, first.to.start, Some(undo)),
            ))
        }
    }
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
    let (target, _, check) = match prepare(config, db, lesson_id, whole_series, back_to).await? {
        Ok(prepared) => prepared,
        Err(screen) => return Ok(screen),
    };
    let taken = "Прежнее время уже занято, перенос не отменить";
    if !check.taken.is_empty() {
        return Ok(back_to_lesson(taken, lesson_id));
    }
    // Урок, перенесённый отдельно, возвращается в свою серию.
    let regroup: Vec<_> = match series_id {
        Some(series_id) if !target.whole_series => vec![(lesson_id, Some(series_id))],
        _ => Vec::new(),
    };
    let back = Some(Action::OpenLesson { lesson_id });
    let moved = match write(config, db, &target, &check.free, &regroup, back).await? {
        Ok(moved) => moved,
        Err(screen) => return Ok(screen),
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

/// Пишет свободные переносы в базу. В `Err` — экран, если нового времени нет
/// из-за перевода часов; `back` — куда с него вернуться.
async fn write(
    config: &Config,
    db: &Db,
    target: &Target,
    free: &[Move],
    regroup: &[(i64, Option<i64>)],
    back: Option<Action>,
) -> Result<Result<Moving, Screen>> {
    // Старое начало берём из базы как есть: по нему урок ищется при обновлении,
    // а обратный перевод из местного времени при переводе часов мог бы промахнуться.
    let old: HashMap<i64, DateTime<Utc>> =
        target.lessons.iter().map(|l| (l.id, l.starts_at)).collect();
    let moves: Option<Vec<_>> = free
        .iter()
        .map(|m| {
            Some(LessonMove {
                lesson_id: m.lesson_id,
                from: old[&m.lesson_id],
                to: service::to_utc(config, m.to)?,
            })
        })
        .collect();
    let Some(moves) = moves else {
        return Ok(Err(Screen::notice(
            "Такого времени нет из-за перевода часов",
            back,
        )));
    };
    Ok(Ok(db.move_lessons(&moves, regroup).await?))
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

/// Общие проверки подтверждения и сохранения: урок на месте, новое время не прошло
/// и отличается от старого. Возвращает, что переносится, все переносы по порядку
/// и их разбивку на свободные и занятые, а в `Err` — экран с отказом.
async fn prepare(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    start: NaiveDateTime,
) -> Result<Result<(Target, Vec<Move>, MoveCheck), Screen>> {
    let target = match target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(screen) => return Ok(Err(screen)),
    };
    let back = Some(Action::MovePickTime {
        lesson_id,
        whole_series,
        date: start.date(),
    });
    let current = target.start(config);
    // Сюда же попадает повторное нажатие «перенести»: урок уже стоит на новом месте.
    if start == current {
        return Ok(Err(back_to_lesson("Урок уже в это время", lesson_id)));
    }
    // Выбранный урок в серии самый ранний, так что остальные тем более не в прошлом.
    if start < config.now().naive_local() {
        return Ok(Err(Screen::notice("Это время уже прошло", back)));
    }

    let moves = shift_lessons(&target.local(config), start - current);
    let (Some(first), Some(last)) = (moves.first(), moves.last()) else {
        return Ok(Err(Screen::notice("Нечего переносить", back)));
    };
    // Нужны и новые места, и старые: урок, оставшийся на месте, тоже занимает время.
    let from = first.from.start.min(first.to.start);
    let to = last.from.end.max(last.to.end);
    let busy = service::local_busy_lessons(config, db, from, to).await?;
    let check = check_moves(&moves, &busy);
    Ok(Ok((target, moves, check)))
}

/// Занятое время без переносимых уроков: урок 16:00 не должен мешать сам себе
/// встать на 16:30, а урок серии — встать на место следующего, который тоже уезжает.
async fn others_busy(
    config: &Config,
    db: &Db,
    target: &Target,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> Result<Vec<Interval<NaiveDateTime>>> {
    let mut busy = service::local_busy_lessons(config, db, from, to).await?;
    let moving = target.ids();
    busy.retain(|(id, _)| !moving.contains(id));
    Ok(busy.into_iter().map(|(_, time)| time).collect())
}

/// Свободные начала в день `day` для выбранного урока, кроме его текущего времени.
fn free_starts(
    config: &Config,
    target: &Target,
    day: NaiveDate,
    busy: &[Interval<NaiveDateTime>],
    now: NaiveDateTime,
) -> Vec<NaiveDateTime> {
    let current = target.start(config);
    service::day_free_slots(config, target.minutes(), day, busy, now)
        .into_iter()
        .map(|slot| day.and_time(slot))
        .filter(|&start| start != current)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
