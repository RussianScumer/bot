//! Перенос урока или серии: проверки, запись в базу и уведомление. Экранов и кнопок здесь нет.
//!
//! Урок, перенесённый отдельно от серии, из неё выходит (`series_id` становится `NULL`)
//! и дальше живёт как разовый. Останься он в серии, следующий перенос всей серии
//! сдвинул бы его на ту же разницу, и он уехал бы туда, где его никто не ждёт.
//! Для репетитора это читается просто: «эту неделю перенесли, остальные по-прежнему
//! по вторникам». По той же причине из серии выходят уроки, которые при переносе серии
//! остались на старом месте, потому что их новое время занято: ритм серии они уже
//! не держат.

use super::{Refusal, locked};
use crate::config::Config;
use crate::db::{Db, LessonMove, Moving};
use crate::models::LessonDetails;
use crate::schedule::{Interval, Move, MoveCheck, check_moves, shift_lessons};
use crate::{notify, text};
use anyhow::Result;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};
use std::collections::{HashMap, HashSet};
use teloxide::prelude::*;

/// Что переносится: выбранный урок и, если переносится серия, все её следующие уроки.
pub struct Target {
    pub lesson: LessonDetails,
    /// Переносимые уроки по времени начала, выбранный первым.
    pub lessons: Vec<LessonDetails>,
    /// Переносится серия. У разового урока всегда `false`, что бы ни пришло в запросе.
    pub whole_series: bool,
}

impl Target {
    fn ids(&self) -> HashSet<i64> {
        self.lessons.iter().map(|l| l.id).collect()
    }

    /// Текущее начало выбранного урока по местному времени.
    pub fn start(&self, config: &Config) -> NaiveDateTime {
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

/// Что получится от переноса: уроки, все переносы по порядку и их разбивка
/// на свободные и занятые.
pub struct Prepared {
    pub target: Target,
    /// Все переносы по порядку, выбранный первым.
    pub moves: Vec<Move>,
    pub check: MoveCheck,
}

impl Prepared {
    /// Строка подтверждения без названия урока.
    pub fn summary(&self) -> String {
        let first = self.moves[0];
        if self.target.whole_series && self.moves.len() > 1 {
            format!(
                "{} {}",
                text::count(self.moves.len(), ["урок", "урока", "уроков"]),
                text::series_move(first.from.start, first.to.start, &[])
            )
        } else {
            text::lesson_move(first.from.start, first.to.start)
        }
    }
}

/// Итог переноса.
pub struct Moved {
    pub target: Target,
    /// `check.free` — реально перенесённые уроки; `free[0]` — опора отмены.
    pub check: MoveCheck,
    pub summary: String,
    /// Ученику сообщение дошло (`true`, если сообщать некому).
    pub delivered: bool,
}

impl Moved {
    /// Сообщение репетитору об успехе, как его показывает бот.
    pub fn done_text(&self) -> String {
        let name = &self.target.lesson.title;
        let summary = &self.summary;
        let mut done = if self.target.whole_series && self.target.lessons.len() > 1 {
            format!("Уроки перенесены. {name}: {summary}")
        } else {
            format!("Урок перенесён. {name}: {summary}")
        };
        if !self.delivered {
            done.push_str("\nУченику сообщение не доставлено");
        }
        done
    }
}

/// Перечитывает урок и собирает, что переносится. В `Err` — отказ.
pub async fn target(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Result<Target, Refusal>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(Err(Refusal::Locked(reason)));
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

/// Общие проверки подтверждения и сохранения: урок на месте, новое время не прошло
/// и отличается от старого. Возвращает, что переносится, все переносы по порядку
/// и их разбивку на свободные и занятые, а в `Err` — отказ.
pub async fn prepare(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    start: NaiveDateTime,
) -> Result<Result<Prepared, Refusal>> {
    let target = match target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let current = target.start(config);
    // Сюда же попадает повторное нажатие «перенести»: урок уже стоит на новом месте.
    if start == current {
        return Ok(Err(Refusal::Locked("Урок уже в это время")));
    }
    // Выбранный урок в серии самый ранний, так что остальные тем более не в прошлом.
    if start < config.now().naive_local() {
        return Ok(Err(Refusal::Invalid("Это время уже прошло".to_string())));
    }

    let moves = shift_lessons(&target.local(config), start - current);
    let (Some(first), Some(last)) = (moves.first(), moves.last()) else {
        return Ok(Err(Refusal::Invalid("Нечего переносить".to_string())));
    };
    // Нужны и новые места, и старые: урок, оставшийся на месте, тоже занимает время.
    let from = first.from.start.min(first.to.start);
    let to = last.from.end.max(last.to.end);
    let busy = super::local_busy_lessons(config, db, from, to).await?;
    let check = check_moves(&moves, &busy);
    Ok(Ok(Prepared {
        target,
        moves,
        check,
    }))
}

/// Переносит уроки и уведомляет ученика. Всё проверяется заново, а повторное нажатие
/// ловит оптимистическая блокировка в `Db::move_lessons`.
pub async fn commit(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    start: NaiveDateTime,
    skip_taken: bool,
) -> Result<Result<Moved, Refusal>> {
    let Prepared { target, check, .. } =
        match prepare(config, db, lesson_id, whole_series, start).await? {
            Ok(prepared) => prepared,
            Err(refusal) => return Ok(Err(refusal)),
        };
    if check.free.is_empty() || (!check.taken.is_empty() && !skip_taken) {
        return Ok(Err(Refusal::Changed));
    }

    let regroup: Vec<_> = if target.whole_series {
        check.taken.iter().map(|m| (m.lesson_id, None)).collect()
    } else if target.lesson.series_id.is_some() {
        vec![(target.lesson.id, None)]
    } else {
        Vec::new()
    };
    match write(config, db, &target, &check.free, &regroup).await? {
        Err(refusal) => return Ok(Err(refusal)),
        Ok(Moving::Conflicts(_)) => return Ok(Err(Refusal::Changed)),
        Ok(Moving::Stale) => {
            return Ok(Err(Refusal::Locked("Урок уже перенесён или отменён")));
        }
        Ok(Moving::Moved) => {}
    }

    // Опора отмены — первый перенесённый урок. Выбранный мог остаться на месте,
    // если его новое время было занято, а от первого перенесённого `target`
    // при отмене найдёт ровно перенесённые уроки серии.
    let first = check.free[0];
    let (summary, notice) = if target.whole_series && target.lessons.len() > 1 {
        let skipped: Vec<_> = check.taken.iter().map(|m| m.from.start).collect();
        let summary = text::series_move(first.from.start, first.to.start, &skipped);
        let notice = format!("Занятия переносятся {summary}");
        (summary, notice)
    } else {
        let summary = text::lesson_move(first.from.start, first.to.start);
        let notice = format!("Урок перенесён: {summary}");
        (summary, notice)
    };
    let recipients = db.lesson_recipients(target.lesson.id).await?;
    let delivered = notify::send_all(bot, &recipients, &notice).await;
    Ok(Ok(Moved {
        target,
        check,
        summary,
        delivered,
    }))
}

/// Дни из `days` дней начиная с `from`, куда выбранный урок можно перенести, и свободные
/// начала в каждом. Дни без свободного времени не попадают в список.
pub async fn free_days(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    from: NaiveDate,
    days: u32,
) -> Result<Result<(Target, Vec<(NaiveDate, Vec<NaiveDateTime>)>), Refusal>> {
    let target = match target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let now = config.now().naive_local();
    let start = from.and_time(NaiveTime::MIN);
    let busy = others_busy(
        config,
        db,
        &target,
        start,
        start + TimeDelta::days(days as i64),
    )
    .await?;
    let list = from
        .iter_days()
        .take(days as usize)
        .map(|day| (day, free_starts(config, &target, day, &busy, now)))
        .filter(|(_, starts)| !starts.is_empty())
        .collect();
    Ok(Ok((target, list)))
}

/// Пишет свободные переносы в базу. В `Err` — отказ, если нового времени нет
/// из-за перевода часов. Отмена переноса в боте идёт через эту же функцию.
pub(crate) async fn write(
    config: &Config,
    db: &Db,
    target: &Target,
    free: &[Move],
    regroup: &[(i64, Option<i64>)],
) -> Result<Result<Moving, Refusal>> {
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
                to: super::to_utc(config, m.to)?,
            })
        })
        .collect();
    let Some(moves) = moves else {
        return Ok(Err(Refusal::Invalid(
            "Такого времени нет из-за перевода часов".to_string(),
        )));
    };
    Ok(Ok(db.move_lessons(&moves, regroup).await?))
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
    let mut busy = super::local_busy_lessons(config, db, from, to).await?;
    let moving = target.ids();
    busy.retain(|(id, _)| !moving.contains(id));
    Ok(busy.into_iter().map(|(_, time)| time).collect())
}

/// Свободные начала в день `day` для выбранного урока, кроме его текущего времени.
pub(crate) fn free_starts(
    config: &Config,
    target: &Target,
    day: NaiveDate,
    busy: &[Interval<NaiveDateTime>],
    now: NaiveDateTime,
) -> Vec<NaiveDateTime> {
    let current = target.start(config);
    super::day_free_slots(config, target.minutes(), day, busy, now)
        .into_iter()
        .map(|slot| day.and_time(slot))
        .filter(|&start| start != current)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{User, Who};
    use crate::service::booking;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-moving-{name}-{}.db", std::process::id()));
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

    /// Группа с уроками: id созданных уроков по порядку.
    async fn group_lessons(db: &Db, name: &str, start: NaiveDateTime, weeks: u32) -> Vec<i64> {
        let group = db.upsert_group(name).await.unwrap();
        let booked = booking::commit(
            &bot(),
            &config(),
            db,
            Who::Group(group.id),
            start,
            weeks,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        booked.lessons.iter().map(|l| l.id).collect()
    }

    #[tokio::test]
    async fn prepare_refuses_like_the_bot() {
        let (db, path) = open("prepare").await;
        let config = config();
        let id = group_lessons(&db, "Python", tomorrow(10), 1).await[0];

        let refusal = |r: Result<Result<Prepared, Refusal>>| r.unwrap().err().unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, id + 100, false, tomorrow(11)).await),
            Refusal::NotFound("Урок не найден")
        );
        assert_eq!(
            refusal(prepare(&config, &db, id, false, tomorrow(10)).await),
            Refusal::Locked("Урок уже в это время")
        );
        let past = config.now().naive_local() - TimeDelta::hours(1);
        assert_eq!(
            refusal(prepare(&config, &db, id, false, past).await),
            Refusal::Invalid("Это время уже прошло".to_string())
        );
        db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, id, false, tomorrow(11)).await),
            Refusal::Locked("Урок отменён")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_moves_series_and_refuses_taken() {
        let (db, path) = open("series").await;
        let config = config();
        let bot = bot();
        let ids = group_lessons(&db, "Python", tomorrow(10), 3).await;
        group_lessons(&db, "Java", tomorrow(14), 1).await;
        let first = ids[0];

        let prepared = prepare(&config, &db, first, true, tomorrow(14))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(prepared.moves.len(), 3);
        assert_eq!(prepared.check.taken.len(), 1);
        assert_eq!(prepared.check.free.len(), 2);

        let strict = commit(&bot, &config, &db, first, true, tomorrow(14), false)
            .await
            .unwrap();
        assert_eq!(strict.err(), Some(Refusal::Changed));

        let moved = commit(&bot, &config, &db, first, true, tomorrow(12), false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(moved.check.free.len(), 3);
        assert!(moved.delivered);
        assert!(
            moved
                .done_text()
                .starts_with("Уроки перенесены. 👥 Python: ")
        );

        let again = commit(&bot, &config, &db, first, true, tomorrow(12), false)
            .await
            .unwrap();
        assert_eq!(again.err(), Some(Refusal::Locked("Урок уже в это время")));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_reports_undelivered_to_student() {
        let (db, path) = open("student").await;
        let config = config();
        db.upsert_user(&User {
            id: 1,
            username: None,
            name: "Иван".to_string(),
        })
        .await
        .unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let booked = booking::commit(
            &bot(),
            &config,
            &db,
            Who::Student(ivan.id),
            tomorrow(10),
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap();
        let id = booked.lessons[0].id;

        let moved = commit(&bot(), &config, &db, id, false, tomorrow(11), false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(!moved.delivered);
        assert_eq!(
            moved.done_text(),
            format!(
                "Урок перенесён. Иван: {}\nУченику сообщение не доставлено",
                moved.summary
            )
        );
        let lesson = db.lesson(id).await.unwrap().unwrap();
        assert_eq!(config.local(lesson.starts_at), tomorrow(11));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn free_days_ignores_own_time() {
        let (db, path) = open("days").await;
        let mut config = config();
        config.step_minutes = 30;
        let id = group_lessons(&db, "Python", tomorrow(10), 1).await[0];
        group_lessons(&db, "Java", tomorrow(12), 1).await;
        let date = tomorrow(10).date();

        let (_, days) = free_days(&config, &db, id, false, date, 1)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(days.len(), 1);
        let starts = &days[0].1;
        assert!(!starts.contains(&tomorrow(10)));
        assert!(!starts.contains(&tomorrow(12)));
        assert!(starts.contains(&tomorrow(9)));
        assert!(starts.contains(&tomorrow(11)));
        // Старт, пересекающий прежнее время самого урока, свободен; чужой урок по-прежнему мешает.
        let at = |h, m| tomorrow(h) + TimeDelta::minutes(m);
        assert!(starts.contains(&at(9, 30)));
        assert!(starts.contains(&at(10, 30)));
        assert!(!starts.contains(&at(11, 30)));
        assert!(!starts.contains(&at(12, 30)));

        let gone = free_days(&config, &db, id + 100, false, date, 1)
            .await
            .unwrap();
        assert_eq!(gone.err(), Some(Refusal::NotFound("Урок не найден")));
        let _ = std::fs::remove_file(&path);
    }
}
