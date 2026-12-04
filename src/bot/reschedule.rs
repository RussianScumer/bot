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
use crate::service::{Refusal, moving, swapping};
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

/// Ближайшие дни, куда выбранный урок можно перенести или с чем его поменять.
pub async fn days_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Screen> {
    let now = config.now().naive_local();
    let (target, days) = match swapping::days(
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
    // День предложен и когда в нём есть лишь время для обмена: список `days`
    // уже отсекает дни, где пусты обе половины.
    let buttons: Vec<_> = days
        .into_iter()
        .map(|slots| {
            button(
                text::day_button(slots.day),
                Action::MovePickTime {
                    lesson_id,
                    whole_series,
                    date: slots.day,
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

/// Время в выбранный день: свободные начала и начала чужих уроков, с которыми
/// можно поменяться.
pub async fn times_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    date: NaiveDate,
) -> Result<Screen> {
    let (target, days) = match swapping::days(config, db, lesson_id, whole_series, date, 1).await? {
        Ok(found) => found,
        Err(refusal) => return Ok(refused(lesson_id, None, refusal)),
    };
    let back = Some(Action::MovePickDay {
        lesson_id,
        whole_series,
    });
    // Обе половины одного дня в одном хронологическом списке: свободные начала —
    // кнопки переноса, занятые — кнопки обмена с фамилией второго ученика.
    // При `whole_series` обменов нет, и список совпадает с прежним.
    let mut slots: Vec<_> = days
        .into_iter()
        .flat_map(|day| {
            let free = day.free.into_iter().map(|start| (start, None));
            let swaps = day
                .swaps
                .into_iter()
                .map(|(start, other)| (start, Some(other)));
            free.chain(swaps)
        })
        .collect();
    slots.sort_by_key(|(start, _)| *start);
    let buttons: Vec<_> = slots
        .into_iter()
        .map(|(start, other)| match other {
            None => button(
                text::time(start),
                Action::MoveConfirm {
                    lesson_id,
                    whole_series,
                    start,
                },
            ),
            Some(other) => button(
                format!("{} ⇄ {}", text::time(start), other.title),
                Action::SwapConfirm { lesson_id, start },
            ),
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

/// Экран подтверждения обмена: оба урока и их новые времена. `warning` — почему он
/// показан снова вместо сохранения.
pub async fn swap_confirm_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    start: NaiveDateTime,
    warning: Option<&str>,
) -> Result<Screen> {
    let pair = match swapping::prepare(config, db, lesson_id, start).await? {
        Ok(pair) => pair,
        Err(refusal) => {
            let back = pick_time(lesson_id, false, start);
            return Ok(refused(lesson_id, back, refusal));
        }
    };
    // Обмен никогда не двигает серию, поэтому возврат — к выбору времени.
    let back = pick_time(lesson_id, false, start);

    let mut lines = Vec::new();
    if let Some(warning) = warning {
        lines.push(warning.to_string());
    }
    lines.push("Меняются местами:".to_string());
    let [a_move, b_move] = pair.moves;
    lines.push(format!(
        "{}: {}",
        pair.lesson.title,
        text::lesson_move(a_move.from.start, a_move.to.start)
    ));
    lines.push(format!(
        "{}: {}",
        pair.other.title,
        text::lesson_move(b_move.from.start, b_move.to.start)
    ));
    match (pair.lesson.series_id, pair.other.series_id) {
        (Some(_), Some(_)) => lines.push("Оба урока выйдут из своих серий.".to_string()),
        (Some(_), None) => lines.push(format!("{} выйдет из серии.", pair.lesson.title)),
        (None, Some(_)) => lines.push(format!("{} выйдет из серии.", pair.other.title)),
        (None, None) => {}
    }
    lines.push("Поменяться местами?".to_string());
    let buttons = vec![button(
        "Поменяться местами",
        Action::DoSwap { lesson_id, start },
    )];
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

/// Меняет уроки местами и показывает итог. Отмены кнопкой нет: повторный обмен
/// теми же уроками возвращает всё как было.
pub async fn swap_save(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    start: NaiveDateTime,
) -> Result<Screen> {
    let swap = match swapping::commit(bot, config, db, lesson_id, start).await? {
        Ok(swap) => swap,
        Err(Refusal::Changed) => {
            let changed = Refusal::Changed.text();
            return swap_confirm_screen(config, db, lesson_id, start, Some(&changed)).await;
        }
        Err(refusal) => {
            let back = pick_time(lesson_id, false, start);
            return Ok(refused(lesson_id, back, refusal));
        }
    };
    // Новое начало выбранного урока — `moves[0]`: `Pair` собирает A первым.
    let new_start = swap.pair.moves[0].to.start;
    Ok(Screen::new(
        swap.done_text(),
        done_keyboard(lesson_id, new_start, None),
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
    use crate::models::{Student, User, Who};
    use crate::service::booking;
    use chrono::NaiveTime;
    use teloxide::types::InlineKeyboardButtonKind;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-reschedule-{name}-{}.db",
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
            homework_reminders: Vec::new(),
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
            fcm_service_account: None,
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

    /// Уроки ученика или группы, начиная с `start`; id созданных уроков по порядку.
    async fn book(db: &Db, who: Who, start: NaiveDateTime, weeks: u32) -> Vec<i64> {
        booking::commit(&bot(), &config(), db, who, start, weeks, false)
            .await
            .unwrap()
            .ok()
            .unwrap()
            .lessons
            .iter()
            .map(|l| l.id)
            .collect()
    }

    /// Все кнопки экрана как `(текст, callback_data)`.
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

    #[tokio::test]
    async fn times_screen_lists_free_and_swap_times_in_order() {
        let (db, path) = open("times").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan_lesson = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        book(&db, Who::Student(petr.id), tomorrow(12), 1).await;

        let screen = times_screen(&config, &db, ivan_lesson, false, tomorrow(10).date())
            .await
            .unwrap();
        // Только кнопки времени, в том порядке, в котором они стоят в клавиатуре.
        let times: Vec<_> = buttons(&screen)
            .into_iter()
            .filter(|(_, data)| data.starts_with("mc:") || data.starts_with("sc:"))
            .collect();
        let texts: Vec<_> = times.iter().map(|(text, _)| text.as_str()).collect();
        // Своё время не предлагается, занятое — с фамилией второго ученика.
        assert_eq!(
            texts,
            [
                "09:00",
                "11:00",
                "12:00 ⇄ Пётр",
                "13:00",
                "14:00",
                "15:00",
                "16:00",
                "17:00",
                "18:00",
                "19:00",
                "20:00",
            ]
        );
        let (swap_text, swap_data) = &times[2];
        assert_eq!(swap_text, "12:00 ⇄ Пётр");
        assert_eq!(
            swap_data,
            &format!("sc:{ivan_lesson}:{}", tomorrow(12).format("%Y%m%d%H%M"))
        );
        for (text, data) in &times {
            if !data.starts_with("sc:") {
                assert!(data.starts_with("mc:"), "{text}: не кнопка переноса");
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn times_screen_of_a_series_has_no_swap_buttons() {
        let (db, path) = open("series").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan_lesson = book(&db, Who::Student(ivan.id), tomorrow(10), 2).await[0];
        book(&db, Who::Student(petr.id), tomorrow(12), 1).await;

        let screen = times_screen(&config, &db, ivan_lesson, true, tomorrow(10).date())
            .await
            .unwrap();
        let times = buttons(&screen);
        assert!(times.iter().any(|(_, data)| data.starts_with("mc:"))); // перенос остался;
        assert!(!times.iter().any(|(text, _)| text.contains('⇄')));
        assert!(!times.iter().any(|(_, data)| data.starts_with("sc:")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn days_screen_offers_a_day_with_only_swap_times() {
        let (db, path) = open("day-swap").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let fedya = student(&db, 3, "Федя").await;
        // Завтра свободных окон не осталось: уроки Феди занимают все часы, кроме
        // полудня, где стоит Пётр. Занято всё, поэтому меняться можно с любым из
        // этих уроков — день предлагается не свободным временем, а одними обменами.
        for hour in 9..21 {
            if hour == 12 {
                continue;
            }
            book(&db, Who::Student(fedya.id), tomorrow(hour), 1).await;
        }
        book(&db, Who::Student(petr.id), tomorrow(12), 1).await;
        let a_day = tomorrow(10).date() + TimeDelta::days(2);
        let ivan_lesson = book(
            &db,
            Who::Student(ivan.id),
            a_day.and_hms_opt(10, 0, 0).unwrap(),
            1,
        )
        .await[0];

        let screen = days_screen(&config, &db, ivan_lesson, false).await.unwrap();
        let want = (
            text::day_button(tomorrow(10).date()),
            Action::MovePickTime {
                lesson_id: ivan_lesson,
                whole_series: false,
                date: tomorrow(10).date(),
            }
            .to_string(),
        );
        assert!(
            buttons(&screen).contains(&want),
            "день только с обменом не предлагается"
        );
        // Предпосылка: в этом дне нет ни одного свободного окна — экран времени
        // состоит из одних кнопок обмена (`sc:`), переносить (`mc:`) некуда.
        let time_screen = times_screen(&config, &db, ivan_lesson, false, tomorrow(10).date())
            .await
            .unwrap();
        let times: Vec<_> = buttons(&time_screen)
            .into_iter()
            .filter(|(_, data)| data.starts_with("mc:") || data.starts_with("sc:"))
            .collect();
        assert!(
            !times.iter().any(|(_, data)| data.starts_with("mc:")),
            "в дне осталось свободное время"
        );
        assert!(
            times
                .iter()
                .any(|(text, data)| text == "12:00 ⇄ Пётр" && data.starts_with("sc:")),
            "обмен с уроком Петра не предлагается"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn swap_confirm_screen_shows_both_legs_and_series_warning() {
        let (db, path) = open("confirm").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan_lesson = book(&db, Who::Student(ivan.id), tomorrow(10), 2).await[0];
        book(&db, Who::Student(petr.id), tomorrow(12), 1).await;

        let screen = swap_confirm_screen(&config, &db, ivan_lesson, tomorrow(12), None)
            .await
            .unwrap();
        assert_eq!(
            screen.text,
            [
                "Меняются местами:",
                &format!("Иван: {}", text::lesson_move(tomorrow(10), tomorrow(12))),
                &format!("Пётр: {}", text::lesson_move(tomorrow(12), tomorrow(10))),
                "Иван выйдет из серии.",
                "Поменяться местами?",
            ]
            .join("\n")
        );
        assert_eq!(
            buttons(&screen),
            [
                (
                    "Поменяться местами".to_string(),
                    Action::DoSwap {
                        lesson_id: ivan_lesson,
                        start: tomorrow(12),
                    }
                    .to_string(),
                ),
                (
                    "« Назад".to_string(),
                    Action::MovePickTime {
                        lesson_id: ivan_lesson,
                        whole_series: false,
                        date: tomorrow(12).date(),
                    }
                    .to_string(),
                ),
                ("Выйти".to_string(), "x".to_string()),
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn swap_save_exchanges_both_and_says_so() {
        let (db, path) = open("save").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan_lesson = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        let petr_lesson = book(&db, Who::Student(petr.id), tomorrow(12), 1).await[0];

        let screen = swap_save(&bot(), &config, &db, ivan_lesson, tomorrow(12))
            .await
            .unwrap();
        assert_eq!(
            db.lesson(ivan_lesson).await.unwrap().unwrap().starts_at,
            tomorrow(12).and_utc()
        );
        assert_eq!(
            db.lesson(petr_lesson).await.unwrap().unwrap().starts_at,
            tomorrow(10).and_utc()
        );
        assert!(screen.text.starts_with("Уроки поменялись местами."));
        // Бот никуда не дозвонился, и экран это честно говорит.
        assert!(screen.text.ends_with("Ученику сообщение не доставлено"));
        let buttons = buttons(&screen);
        assert!(buttons.iter().any(|(text, _)| text == "Открыть урок"));
        assert!(buttons.iter().any(|(text, _)| text == "« К неделе"));
        assert!(
            !buttons.iter().any(|(_, data)| data.starts_with("un:")),
            "у обмена не должно быть кнопки отмены"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn swap_save_refuses_a_stale_pair() {
        let (db, path) = open("stale").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan_lesson = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        let petr_lesson = book(&db, Who::Student(petr.id), tomorrow(12), 1).await[0];
        swap_save(&bot(), &config, &db, ivan_lesson, tomorrow(12))
            .await
            .unwrap();

        // Повторное нажатие той же кнопки: урок уже стоит на выбранном времени.
        let again = swap_save(&bot(), &config, &db, ivan_lesson, tomorrow(12))
            .await
            .unwrap();
        assert_eq!(again.text, "Урок уже в это время");
        assert_eq!(
            db.lesson(ivan_lesson).await.unwrap().unwrap().starts_at,
            tomorrow(12).and_utc()
        );
        assert_eq!(
            db.lesson(petr_lesson).await.unwrap().unwrap().starts_at,
            tomorrow(10).and_utc()
        );
        // А на свободное время обмена нет вовсе.
        let free = swap_save(&bot(), &config, &db, ivan_lesson, tomorrow(14))
            .await
            .unwrap();
        assert_eq!(free.text, "Это время свободно, меняться не с чем");
        let _ = std::fs::remove_file(&path);
    }
}
