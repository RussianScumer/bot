//! Запись уроков: проверка, сохранение и свободные дни. Бот и веб-приложение
//! вызывают одно и то же.

use super::{Refusal, Target, day_free_slots, to_utc};
use crate::config::Config;
use crate::db::{Booking, Db, UtcInterval};
use crate::models::{Lesson, Who};
use crate::schedule::{Interval, SeriesCheck, check_series, weekly_series};
use crate::{notify, text};
use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use teloxide::prelude::*;

/// Результат проверки записи: кого, все начала серии и их разбивка
/// на свободные и занятые.
pub struct Prepared {
    pub target: Target,
    /// Каждое начало серии по порядку.
    pub starts: Vec<NaiveDateTime>,
    pub check: SeriesCheck,
    /// Разрешённая длительность в минутах: поле владельца или глобальное.
    pub minutes: u64,
}

impl Prepared {
    /// Сводка для экрана подтверждения.
    pub fn summary(&self) -> String {
        text::lessons_summary(&self.starts, &[])
    }
}

/// Созданные уроки.
pub struct Booked {
    pub target: Target,
    /// Созданные уроки по порядку начала.
    pub lessons: Vec<Lesson>,
    pub summary: String,
    /// Ученику сообщение дошло; для группы сообщений нет, поэтому `true`.
    pub delivered: bool,
}

impl Booked {
    /// Сообщение репетитору об успехе, как его показывает бот.
    pub fn done_text(&self) -> String {
        let one = self.lessons.len() == 1;
        let title = self.target.title();
        let summary = &self.summary;
        match &self.target {
            Target::Student(_) => {
                let mut done = match one {
                    true => format!("Урок добавлен. {title}: {summary}"),
                    false => format!("Уроки добавлены. {title}: {summary}"),
                };
                if !self.delivered {
                    done.push_str("\nУченику сообщение не доставлено");
                }
                done
            }
            // В группе пока может никого не быть: участникам скажут, когда их добавят.
            Target::Group(_) => match one {
                true => format!("Занятие добавлено. {title}: {summary}"),
                false => format!("Занятия добавлены. {title}: {summary}"),
            },
        }
    }
}

/// Общие проверки подтверждения и сохранения: ученик на месте, время не прошло,
/// серия допустимой длины.
pub async fn prepare(
    config: &Config,
    db: &Db,
    who: Who,
    start: NaiveDateTime,
    weeks: u32,
) -> Result<Result<Prepared, Refusal>> {
    let Some(target) = super::target(db, who).await? else {
        return Ok(Err(Refusal::NotFound(match who {
            Who::Student(_) => "Ученика нет в списке",
            Who::Group(_) => "Группы нет в списке",
        })));
    };
    if start < config.now().naive_local() {
        return Ok(Err(Refusal::Invalid("Это время уже прошло".to_string())));
    }
    let starts: Vec<_> = match weekly_series(start, weeks) {
        Ok(series) => series.collect(),
        Err(err) => {
            return Ok(Err(Refusal::Invalid(format!(
                "Серия не длиннее {} недель",
                err.max
            ))));
        }
    };
    let (Some(&first), Some(&last)) = (starts.first(), starts.last()) else {
        return Ok(Err(Refusal::Invalid("Нечего создавать".to_string())));
    };
    let minutes = target.lesson_minutes(config);
    let lesson = TimeDelta::minutes(minutes as i64);
    let busy = super::local_busy(config, db, first, last + lesson).await?;
    let check = check_series(starts.iter().copied(), lesson, &busy);
    Ok(Ok(Prepared {
        target,
        starts,
        check,
        minutes,
    }))
}

/// Сохраняет уроки и уведомляет ученика; участникам группы ничего не шлёт. Всё проверяется заново: кнопка могла
/// пролежать долго, а её данные мог подделать клиент.
pub async fn commit(
    bot: &Bot,
    config: &Config,
    db: &Db,
    who: Who,
    start: NaiveDateTime,
    weeks: u32,
    skip_taken: bool,
) -> Result<Result<Booked, Refusal>> {
    let Prepared {
        target,
        check,
        minutes,
        ..
    } = match prepare(config, db, who, start, weeks).await? {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Err(refusal)),
    };
    if check.free.is_empty() || (!check.taken.is_empty() && !skip_taken) {
        return Ok(Err(Refusal::Changed));
    }
    let Some(intervals) = to_utc_lessons(config, TimeDelta::minutes(minutes as i64), &check.free) else {
        return Ok(Err(Refusal::Invalid(
            "Такого времени нет из-за перевода часов".to_string(),
        )));
    };
    let lessons = match db.add_lessons(who, &intervals).await? {
        Booking::Conflicts(_) => return Ok(Err(Refusal::Changed)),
        Booking::Added(lessons) => lessons,
    };
    let summary = text::lessons_summary(&check.free, &check.taken);
    let delivered = match &target {
        Target::Student(student) => {
            let notice = match lessons.len() == 1 {
                true => format!("Вам назначен урок: {summary}"),
                false => format!("Вам назначены уроки: {summary}"),
            };
            notify::send(bot, student.user_id, notice).await
        }
        Target::Group(_) => true,
    };
    Ok(Ok(Booked {
        target,
        lessons,
        summary,
        delivered,
    }))
}

/// Дни от `from` на `days` дней вперёд, где есть свободное время, с началами уроков.
/// `who` — кого записывают: его длительность задаёт сетку. Сетка справочная:
/// неизвестный или неактивный владелец молча получает глобальную длительность,
/// а `prepare`/`commit` проверяют владельца строго.
pub async fn free_days(
    config: &Config,
    db: &Db,
    who: Option<Who>,
    from: NaiveDate,
    days: u32,
) -> Result<Vec<(NaiveDate, Vec<NaiveDateTime>)>> {
    let minutes = match who {
        None => config.lesson_minutes,
        Some(who) => super::target(db, who)
            .await?
            .map_or(config.lesson_minutes, |target| target.lesson_minutes(config)),
    };
    let now = config.now().naive_local();
    let start = from.and_time(NaiveTime::MIN);
    let busy = super::local_busy(config, db, start, start + TimeDelta::days(days as i64)).await?;
    Ok(from
        .iter_days()
        .take(days as usize)
        .filter_map(|day| {
            let starts: Vec<_> = day_free_slots(config, minutes, day, &busy, now)
                .into_iter()
                .map(|slot| day.and_time(slot))
                .collect();
            (!starts.is_empty()).then_some((day, starts))
        })
        .collect())
}

/// Местные начала уроков в интервалы UTC для базы, каждый урок отдельно: так урок
/// серии остаётся в 17:00 по местному и после перевода часов. Длительность `lesson`
/// задаёт вызывающий (разрешённое поле владельца). `None`, если какого-то
/// времени не бывает (его съел перевод часов вперёд).
fn to_utc_lessons(
    config: &Config,
    lesson: TimeDelta,
    starts: &[NaiveDateTime],
) -> Option<Vec<UtcInterval>> {
    starts
        .iter()
        .map(|&start| to_utc(config, Interval::new(start, start + lesson)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::User;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-booking-{name}-{}.db", std::process::id()));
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

    async fn student(db: &Db, id: i64, name: &str) -> crate::models::Student {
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
    async fn prepare_refuses_like_the_bot() {
        let (db, path) = open("prepare").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let start = tomorrow(10);

        let refusal = |r: Result<Result<Prepared, Refusal>>| r.unwrap().err().unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, Who::Student(ivan.id + 100), start, 1).await),
            Refusal::NotFound("Ученика нет в списке")
        );
        assert_eq!(
            refusal(prepare(&config, &db, Who::Group(999), start, 1).await),
            Refusal::NotFound("Группы нет в списке")
        );
        let past = config.now().naive_local() - TimeDelta::hours(1);
        assert_eq!(
            refusal(prepare(&config, &db, Who::Student(ivan.id), past, 1).await),
            Refusal::Invalid("Это время уже прошло".to_string())
        );
        assert_eq!(
            refusal(prepare(&config, &db, Who::Student(ivan.id), start, 27).await),
            Refusal::Invalid("Серия не длиннее 26 недель".to_string())
        );
        assert_eq!(
            refusal(prepare(&config, &db, Who::Student(ivan.id), start, 0).await),
            Refusal::Invalid("Нечего создавать".to_string())
        );
        assert_eq!(
            Refusal::Changed.text(),
            "Пока вы выбирали, часть времени заняли"
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_books_free_and_refuses_taken() {
        let (db, path) = open("commit").await;
        let config = config();
        let bot = bot();
        let group = db.upsert_group("Python").await.unwrap();
        let ivan = student(&db, 1, "Иван").await;
        let start = tomorrow(10);

        let booked = commit(&bot, &config, &db, Who::Group(group.id), start, 2, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(booked.lessons.len(), 2);
        assert!(booked.delivered);
        assert!(
            booked
                .done_text()
                .starts_with("Занятия добавлены. 👥 Python: ")
        );
        let again = commit(&bot, &config, &db, Who::Group(group.id), start, 2, false)
            .await
            .unwrap();
        assert_eq!(again.err(), Some(Refusal::Changed));

        let who = Who::Student(ivan.id);
        let prepared = prepare(&config, &db, who, start, 3)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(prepared.check.taken.len(), 2);
        assert_eq!(prepared.check.free.len(), 1);
        let strict = commit(&bot, &config, &db, who, start, 3, false)
            .await
            .unwrap();
        assert_eq!(strict.err(), Some(Refusal::Changed));
        let booked = commit(&bot, &config, &db, who, start, 3, true)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(booked.lessons.len(), 1);
        assert!(!booked.delivered);
        let done = booked.done_text();
        assert!(done.starts_with("Урок добавлен. Иван: "));
        assert!(done.ends_with("\nУченику сообщение не доставлено"));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn free_days_skips_busy_starts() {
        let (db, path) = open("days").await;
        let config = config();
        let date = tomorrow(10).date();

        let days = free_days(&config, &db, None, date, 2).await.unwrap();
        assert_eq!(days.len(), 2);
        assert_eq!(days[0].0, date);
        assert!(days[0].1.contains(&tomorrow(10)));

        let group = db.upsert_group("Python").await.unwrap();
        commit(
            &bot(),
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
        .unwrap();
        let days = free_days(&config, &db, None, date, 2).await.unwrap();
        assert!(!days[0].1.contains(&tomorrow(10)));
        assert!(days[0].1.contains(&tomorrow(9)));
        assert!(days[0].1.contains(&tomorrow(11)));

        let yesterday = date - TimeDelta::days(2);
        assert!(
            free_days(&config, &db, None, yesterday, 1)
                .await
                .unwrap()
                .is_empty()
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn owner_minutes_drive_prepare_commit_and_grid() {
        let (db, path) = open("owner-minutes").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let who = Who::Student(ivan.id);
        let day = tomorrow(10).date();

        // NULL — глобальные 60 минут.
        let prepared = prepare(&config, &db, who, tomorrow(10), 1).await.unwrap().ok().unwrap();
        assert_eq!(prepared.minutes, 60);
        let booked = commit(&bot(), &config, &db, who, tomorrow(10), 1, false).await.unwrap().ok().unwrap();
        assert_eq!(booked.lessons[0].ends_at - booked.lessons[0].starts_at, TimeDelta::minutes(60));

        // Поле ученика 90 — проверка, сохранение и сетка.
        db.set_student_lesson_minutes(ivan.id, Some(90)).await.unwrap();
        let prepared = prepare(&config, &db, who, tomorrow(14), 1).await.unwrap().ok().unwrap();
        assert_eq!(prepared.minutes, 90);
        let booked = commit(&bot(), &config, &db, who, tomorrow(14), 1, false).await.unwrap().ok().unwrap();
        assert_eq!(booked.lessons[0].ends_at - booked.lessons[0].starts_at, TimeDelta::minutes(90));

        let days = free_days(&config, &db, Some(who), day, 1).await.unwrap();
        assert!(days[0].1.contains(&tomorrow(19))); // 19:00 + 90 мин = 20:30 ≤ 21:00
        assert!(!days[0].1.contains(&tomorrow(20))); // 20:00 + 90 мин = 21:30 > 21:00
        let default = free_days(&config, &db, None, day, 1).await.unwrap();
        assert!(default[0].1.contains(&tomorrow(20)));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_minutes_drive_commit_and_grid() {
        let (db, path) = open("group-minutes").await;
        let config = config();
        let group = db.upsert_group("Python").await.unwrap();
        db.set_group_lesson_minutes(group.id, Some(120)).await.unwrap();
        let who = Who::Group(group.id);
        let prepared = prepare(&config, &db, who, tomorrow(10), 1).await.unwrap().ok().unwrap();
        assert_eq!(prepared.minutes, 120);
        let booked = commit(&bot(), &config, &db, who, tomorrow(10), 1, false).await.unwrap().ok().unwrap();
        assert_eq!(booked.lessons[0].ends_at - booked.lessons[0].starts_at, TimeDelta::minutes(120));
        let days = free_days(&config, &db, Some(who), tomorrow(10).date(), 1).await.unwrap();
        assert!(days[0].1.contains(&tomorrow(19))); // 19:00 + 2 ч = 21:00
        assert!(!days[0].1.contains(&tomorrow(20)));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn free_days_falls_back_for_unknown_or_inactive() {
        let (db, path) = open("days-fallback").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        db.set_student_lesson_minutes(ivan.id, Some(90)).await.unwrap();
        db.deactivate_student(ivan.user_id).await.unwrap();
        let day = tomorrow(10).date();
        let default = free_days(&config, &db, None, day, 1).await.unwrap();
        for who in [Who::Student(ivan.id), Who::Student(999), Who::Group(999)] {
            assert_eq!(free_days(&config, &db, Some(who), day, 1).await.unwrap(), default);
        }
        let _ = std::fs::remove_file(&path);
    }
}
