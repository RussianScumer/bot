//! Ежедневная сводка репетитору в `DIGEST_TIME`: уроки дня и сколько к каждому
//! прикреплено материалов, чтобы заранее видеть, к чему ещё не готов.
//!
//! Если сводка приходит до конца рабочего дня (`WORK_END`), она про сегодня,
//! иначе — про завтра: вечерняя сводка нужна, чтобы подготовиться к следующему дню.

use crate::bot::keyboards::button;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::{notify, text};
use anyhow::Result;
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use std::{sync::Arc, time::Duration};
use teloxide::{prelude::*, types::InlineKeyboardMarkup};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Фоновая задача. Без `DIGEST_TIME` сводка выключена и задача сразу завершается.
pub async fn run(bot: Bot, config: Arc<Config>, db: Db) {
    let Some(at) = config.digest_time else {
        return;
    };
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(err) = send_due(&bot, &config, &db, at).await {
            log::error!("Не удалось отправить сводку: {err:#}");
        }
    }
}

async fn send_due(bot: &Bot, config: &Config, db: &Db, at: NaiveTime) -> Result<()> {
    let now = config.now().naive_local();
    if now.time() < at {
        return Ok(());
    }
    // Сначала отметка, потом отправка, как у напоминаний: при сбое базы лучше
    // пропустить сводку, чем слать её каждую минуту.
    if !db.mark_digest(now.date()).await? {
        return Ok(());
    }
    let day = digest_day(now.date(), at, config.day_end);
    // Бот лежал весь рабочий день: сводка про уже прошедший день не нужна.
    if day == now.date() && now.time() >= config.day_end {
        return Ok(());
    }

    let from = day.and_time(NaiveTime::MIN);
    let to = from + TimeDelta::days(1);
    // Границы местные, а база в UTC: запас в день с каждой стороны, как в `/week`.
    let lessons: Vec<_> = db
        .lessons_between(
            from.and_utc() - TimeDelta::days(1),
            to.and_utc() + TimeDelta::days(1),
        )
        .await?
        .into_iter()
        .filter(|l| config.local(l.starts_at).date() == day)
        .collect();
    // В день без уроков сводка была бы лишним сообщением.
    if lessons.is_empty() {
        return Ok(());
    }

    let mut items = Vec::new();
    let mut rows = Vec::new();
    for lesson in &lessons {
        let start = config.local(lesson.starts_at);
        let materials = db.material_count(lesson.id).await?;
        items.push(DigestItem {
            start,
            student: &lesson.student_name,
            materials,
        });
        rows.push(vec![button(
            format!("{} {}", text::time(start), lesson.student_name),
            Action::OpenLesson {
                lesson_id: lesson.id,
            },
        )]);
    }
    let digest = digest_text(day, day == now.date(), &items);
    notify::send_with(bot, config.id, digest, InlineKeyboardMarkup::new(rows)).await;
    Ok(())
}

/// Про какой день сводка, отправленная в `at`: до конца рабочего дня — про сегодня,
/// после — про завтра.
fn digest_day(today: NaiveDate, at: NaiveTime, day_end: NaiveTime) -> NaiveDate {
    if at < day_end {
        today
    } else {
        today + TimeDelta::days(1)
    }
}

struct DigestItem<'a> {
    start: NaiveDateTime,
    student: &'a str,
    materials: i64,
}

/// «Сводка на сегодня, вторник, 3.11: 2 урока», затем строка на урок.
fn digest_text(day: NaiveDate, today: bool, items: &[DigestItem]) -> String {
    let when = if today {
        "сегодня"
    } else {
        "завтра"
    };
    let mut lines = vec![format!(
        "Сводка на {when}, {}, {}: {}",
        text::weekday_name(day.weekday()),
        text::date(day),
        text::count(items.len(), ["урок", "урока", "уроков"])
    )];
    for item in items {
        let materials = match item.materials {
            0 => "без материалов".to_string(),
            n => format!("📎 {n}"),
        };
        lines.push(format!(
            "{} {} — {materials}",
            text::time(item.start),
            item.student
        ));
    }
    let unprepared = items.iter().filter(|i| i.materials == 0).count();
    if unprepared > 0 && unprepared < items.len() {
        lines.push(format!("Без материалов: {unprepared} из {}", items.len()));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> NaiveTime {
        NaiveTime::parse_from_str(s, "%H:%M").unwrap()
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    #[test]
    fn morning_digest_is_for_today_evening_for_tomorrow() {
        let today = date("2026-11-03");
        let end = t("21:00");
        assert_eq!(digest_day(today, t("09:00"), end), today);
        assert_eq!(digest_day(today, t("20:59"), end), today);
        assert_eq!(digest_day(today, t("21:00"), end), date("2026-11-04"));
        assert_eq!(digest_day(today, t("22:30"), end), date("2026-11-04"));
    }

    #[test]
    fn text_lists_lessons_and_missing_materials() {
        let day = date("2026-11-03");
        let items = [
            DigestItem {
                start: day.and_time(t("10:00")),
                student: "Иван",
                materials: 2,
            },
            DigestItem {
                start: day.and_time(t("14:00")),
                student: "Маша",
                materials: 0,
            },
        ];
        assert_eq!(
            digest_text(day, true, &items),
            "Сводка на сегодня, вторник, 3.11: 2 урока\n\
             10:00 Иван — 📎 2\n\
             14:00 Маша — без материалов\n\
             Без материалов: 1 из 2"
        );
        assert_eq!(
            digest_text(day, false, &items[..1]),
            "Сводка на завтра, вторник, 3.11: 1 урок\n10:00 Иван — 📎 2"
        );
    }
}
