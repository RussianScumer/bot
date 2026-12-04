//! Длительность урока или серии: проверки, запись в базу и уведомление.
//! Экранов и кнопок здесь нет.
//!
//! Меняется только конец урока: начало, серия, статус и отметки напоминаний
//! остаются. В отличие от переноса, урок не выходит из серии, а занятое время
//! отказывает всю правку целиком — частичного сохранения здесь нет.

use super::{BAD_MINUTES, Refusal, local_busy_lessons, moving};
use crate::config::Config;
use crate::db::{Db, LessonEnd, Moving};
use crate::schedule::{Interval, Move, check_moves};
use crate::{notify, text};
use anyhow::Result;
use chrono::TimeDelta;
use teloxide::prelude::*;

/// Что получится от правки: цель, новая длительность и строка подтверждения.
pub struct Prepared {
    pub target: moving::Target,
    pub minutes: u64,
    pub summary: String,
}

/// Итог правки длительности.
pub struct Changed {
    pub target: moving::Target,
    /// Id изменённых уроков по порядку начала, выбранный первым.
    pub lesson_ids: Vec<i64>,
    pub summary: String,
    /// Ученику сообщение дошло (`true`, если сообщать некому).
    pub delivered: bool,
}

impl Changed {
    /// Сообщение репетитору об успехе, как его показывает бот.
    pub fn done_text(&self) -> String {
        let name = &self.target.lesson.title;
        let summary = &self.summary;
        let mut done = format!("Длительность изменена. {name}: {summary}");
        if !self.delivered {
            done.push_str("\nУченику сообщение не доставлено");
        }
        done
    }
}

/// Общие проверки подтверждения и сохранения: урок на месте, длительность
/// допустима, отличается от текущей и новое время не занято. В `Err` — отказ.
pub async fn prepare(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    minutes: u64,
) -> Result<Result<Prepared, Refusal>> {
    let target = match moving::target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(refusal) => return Ok(Err(refusal)),
    };
    // Целые минуты больше нуля, помещающиеся в TimeDelta.
    let Some(delta) = i64::try_from(minutes)
        .ok()
        .and_then(TimeDelta::try_minutes)
        .filter(|d| *d > TimeDelta::zero())
    else {
        return Ok(Err(Refusal::Invalid(BAD_MINUTES.to_string())));
    };
    // Сюда же попадает повторное нажатие: урок уже такой длительности.
    // Каст безопасен: минуты уже помещаются в i64.
    if (target.lesson.ends_at - target.lesson.starts_at).num_minutes() == minutes as i64 {
        return Ok(Err(Refusal::Locked("Урок уже такой длительности")));
    }
    // Уроки серии остаются на своих началах: конец не должен накрыть следующий
    // урок серии (минуты больше недели). check_moves этого не увидит: правимые
    // уроки исключены из занятых, как при переносе, а здесь они не уезжают.
    if target.lessons.windows(2).any(|w| w[0].starts_at + delta > w[1].starts_at) {
        return Ok(Err(Refusal::Locked("Это время занято другим уроком")));
    }
    let moves: Vec<Move> = target
        .lessons
        .iter()
        .map(|l| {
            let start = config.local(l.starts_at);
            Move {
                lesson_id: l.id,
                from: Interval::new(start, config.local(l.ends_at)),
                to: Interval::new(start, start + delta),
            }
        })
        .collect();
    // Нужны и новые места, и старые: урок, оставшийся на месте, тоже занимает время.
    // Уроков всегда хотя бы один: target() возвращает выбранный урок.
    let first = moves[0];
    let last = moves[moves.len() - 1];
    let from = first.from.start.min(first.to.start);
    let to = last.from.end.max(last.to.end);
    let busy = local_busy_lessons(config, db, from, to).await?;
    let check = check_moves(&moves, &busy);
    if !check.taken.is_empty() {
        return Ok(Err(Refusal::Locked("Это время занято другим уроком")));
    }
    let summary = summary(config, &target, minutes);
    Ok(Ok(Prepared { target, minutes, summary }))
}

/// Строка подтверждения без названия урока.
fn summary(config: &Config, target: &moving::Target, minutes: u64) -> String {
    if target.whole_series && target.lessons.len() > 1 {
        format!(
            "{}, теперь по {minutes} мин",
            text::count(target.lessons.len(), ["урок", "урока", "уроков"])
        )
    } else {
        let lesson = &target.lesson;
        // Конец считается в UTC от неизменного начала: перевода часов здесь нет.
        let new_end = lesson.starts_at + TimeDelta::minutes(minutes as i64);
        format!(
            "{}–{}, было до {}",
            text::moment(config.local(lesson.starts_at)),
            text::time(config.local(new_end)),
            text::time(config.local(lesson.ends_at))
        )
    }
}

/// Пишет новые концы в базу. В `Err` — отказ: время заняли или урок уже изменён.
async fn write(db: &Db, target: &moving::Target, delta: TimeDelta) -> Result<Result<(), Refusal>> {
    // Начало не меняется, поэтому конец считается в UTC без перевода часов:
    // «несуществующего» местного времени здесь не бывает.
    let ends: Vec<LessonEnd> = target
        .lessons
        .iter()
        .map(|l| LessonEnd {
            lesson_id: l.id,
            starts_at: l.starts_at,
            old_end: l.ends_at,
            new_end: l.starts_at + delta,
        })
        .collect();
    match db.set_lesson_ends(&ends).await? {
        Moving::Moved => Ok(Ok(())),
        Moving::Conflicts(_) => Ok(Err(Refusal::Changed)),
        Moving::Stale => Ok(Err(Refusal::Locked("Урок уже изменён или отменён"))),
    }
}

/// Меняет длительность и уведомляет ученика. Всё проверяется заново: кнопка могла
/// пролежать долго, а её данные мог подделать клиент. Гонку при записи ловит
/// оптимистическая блокировка в `Db::set_lesson_ends`.
pub async fn commit(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    minutes: u64,
) -> Result<Result<Changed, Refusal>> {
    let Prepared { target, minutes, summary } =
        match prepare(config, db, lesson_id, whole_series, minutes).await? {
            Ok(prepared) => prepared,
            Err(refusal) => return Ok(Err(refusal)),
        };
    // Минуты проверены в prepare и помещаются в i64.
    if let Err(refusal) = write(db, &target, TimeDelta::minutes(minutes as i64)).await? {
        return Ok(Err(refusal));
    }
    let notice = if target.whole_series && target.lessons.len() > 1 {
        format!("Длительность занятий изменена: {summary}")
    } else {
        format!("Длительность урока изменена: {summary}")
    };
    let lesson_ids: Vec<i64> = target.lessons.iter().map(|l| l.id).collect();
    let recipients = db.lesson_recipients(target.lesson.id).await?;
    let delivered = notify::send_all(bot, &recipients, &notice).await;
    Ok(Ok(Changed { target, lesson_ids, summary, delivered }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Booking;
    use crate::models::{Student, User, Who};
    use crate::service::booking;
    use chrono::{NaiveDateTime, NaiveTime};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-duration-{name}-{}.db", std::process::id()));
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

    async fn student(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User {
            id: user_id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    /// Уроки владельца: id созданных уроков по порядку.
    async fn book(db: &Db, who: Who, start: NaiveDateTime, weeks: u32) -> Vec<i64> {
        let booked = booking::commit(&bot(), &config(), db, who, start, weeks, false)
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
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];

        let refusal = |r: Result<Result<Prepared, Refusal>>| r.unwrap().err().unwrap();
        // Отказы цели идут раньше проверки минут.
        assert_eq!(
            refusal(prepare(&config, &db, id + 100, false, 0).await),
            Refusal::NotFound("Урок не найден")
        );
        assert_eq!(
            refusal(prepare(&config, &db, id, false, 0).await),
            Refusal::Invalid(BAD_MINUTES.to_string())
        );
        assert_eq!(
            refusal(prepare(&config, &db, id, false, u64::MAX).await),
            Refusal::Invalid(BAD_MINUTES.to_string())
        );
        assert_eq!(
            refusal(prepare(&config, &db, id, false, 60).await),
            Refusal::Locked("Урок уже такой длительности")
        );
        db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, id, false, 90).await),
            Refusal::Locked("Урок отменён")
        );

        // Прошедший и идущий урок уже заперты: locked() смотрит на начало.
        let now = crate::service::now_utc(&config);
        let Booking::Added(past) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(
            refusal(prepare(&config, &db, past[0].id, false, 90).await),
            Refusal::Locked("Урок уже прошёл")
        );
        let Booking::Added(running) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(now - TimeDelta::minutes(30), now + TimeDelta::minutes(30))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(
            refusal(prepare(&config, &db, running[0].id, false, 90).await),
            Refusal::Locked("Урок уже прошёл")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_changes_single_end_and_notifies() {
        let (db, path) = open("single").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];

        let prepared = prepare(&config, &db, id, false, 90).await.unwrap().ok().unwrap();
        assert_eq!(prepared.minutes, 90);
        assert_eq!(prepared.target.lessons.len(), 1);
        assert_eq!(
            prepared.summary,
            format!("{}–11:30, было до 11:00", text::moment(tomorrow(10)))
        );

        let changed = commit(&bot(), &config, &db, id, false, 90)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(changed.lesson_ids, [id]);
        // Положительный Telegram id и недоступный бот: сообщение не дошло.
        assert!(!changed.delivered);
        assert_eq!(
            changed.done_text(),
            format!(
                "Длительность изменена. Иван: {}\nУченику сообщение не доставлено",
                changed.summary
            )
        );
        let lesson = db.lesson(id).await.unwrap().unwrap();
        assert_eq!(lesson.starts_at, tomorrow(10).and_utc());
        assert_eq!(lesson.ends_at, tomorrow(10).and_utc() + TimeDelta::minutes(90));
        assert_eq!(lesson.series_id, None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_changes_whole_series_and_keeps_series() {
        let (db, path) = open("series").await;
        let config = config();
        let group = db.upsert_group("Python").await.unwrap();
        let ids = book(&db, Who::Group(group.id), tomorrow(10), 3).await;

        let prepared = prepare(&config, &db, ids[0], true, 90).await.unwrap().ok().unwrap();
        assert_eq!(prepared.target.lessons.len(), 3);
        assert_eq!(prepared.summary, "3 урока, теперь по 90 мин");

        let changed = commit(&bot(), &config, &db, ids[0], true, 90)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(changed.lesson_ids, ids);
        // Участников нет: сообщать некому, доставка считается успешной.
        assert!(changed.delivered);
        assert_eq!(
            changed.done_text(),
            "Длительность изменена. 👥 Python: 3 урока, теперь по 90 мин"
        );
        for id in &ids {
            let lesson = db.lesson(*id).await.unwrap().unwrap();
            assert_eq!(lesson.ends_at, lesson.starts_at + TimeDelta::minutes(90));
            assert_eq!(lesson.series_id, Some(ids[0]));
        }

        // Правка одного урока серии не выводит его из серии (в отличие от переноса).
        let ivan = student(&db, 1, "Иван").await;
        db.toggle_member(group.id, ivan.id).await.unwrap();
        let changed = commit(&bot(), &config, &db, ids[1], false, 120)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(changed.lesson_ids, [ids[1]]);
        // Участник группы с положительным id и недоступный бот: не дошло.
        assert!(!changed.delivered);
        assert_eq!(
            changed.summary,
            format!(
                "{}–12:00, было до 11:30",
                text::moment(tomorrow(10) + TimeDelta::days(7))
            )
        );
        let second = db.lesson(ids[1]).await.unwrap().unwrap();
        assert_eq!(second.ends_at, second.starts_at + TimeDelta::minutes(120));
        assert_eq!(second.series_id, Some(ids[0]));
        // Остальные уроки серии не тронуты.
        for id in [ids[0], ids[2]] {
            let lesson = db.lesson(id).await.unwrap().unwrap();
            assert_eq!(lesson.ends_at, lesson.starts_at + TimeDelta::minutes(90));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn overlap_refuses_extension() {
        let (db, path) = open("overlap").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let petr = student(&db, 3, "Пётр").await;
        let ivan_id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        let maria_id = book(&db, Who::Student(maria.id), tomorrow(11), 1).await[0];
        let petr_id = book(&db, Who::Student(petr.id), tomorrow(14), 1).await[0];

        // Сосед вплотную к старому концу: удлинение занято, ничего не записано.
        let refusal = Refusal::Locked("Это время занято другим уроком");
        assert_eq!(
            prepare(&config, &db, ivan_id, false, 90).await.unwrap().err(),
            Some(refusal.clone())
        );
        assert_eq!(
            commit(&bot(), &config, &db, ivan_id, false, 90).await.unwrap().err(),
            Some(refusal)
        );
        assert_eq!(
            db.lesson(ivan_id).await.unwrap().unwrap().ends_at,
            tomorrow(11).and_utc()
        );
        assert_eq!(
            db.lesson(maria_id).await.unwrap().unwrap().ends_at,
            tomorrow(12).and_utc()
        );

        // Своё старое место не мешает: урок без соседа удлиняется свободно.
        let changed = commit(&bot(), &config, &db, petr_id, false, 90)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(changed.lesson_ids, [petr_id]);
        assert_eq!(
            db.lesson(petr_id).await.unwrap().unwrap().ends_at,
            tomorrow(14).and_utc() + TimeDelta::minutes(90)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn shrinking_frees_time() {
        let (db, path) = open("shrink").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        db.set_student_lesson_minutes(ivan.id, Some(120)).await.unwrap();
        let ivan_id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];

        // Пока Иван занимает 10–12, урок Марии 11–12 не записаться.
        assert_eq!(
            booking::commit(&bot(), &config, &db, Who::Student(maria.id), tomorrow(11), 1, false)
                .await
                .unwrap()
                .err(),
            Some(Refusal::Changed)
        );
        // Иван укорачивается до 30 минут — хвост 10:30–12:00 свободен.
        commit(&bot(), &config, &db, ivan_id, false, 30)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let maria_ids = book(&db, Who::Student(maria.id), tomorrow(11), 1).await;
        assert_eq!(
            db.lesson(maria_ids[0]).await.unwrap().unwrap().ends_at,
            tomorrow(12).and_utc()
        );
        assert_eq!(
            db.lesson(ivan_id).await.unwrap().unwrap().ends_at,
            tomorrow(10).and_utc() + TimeDelta::minutes(30)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn series_conflict_refuses_all() {
        let (db, path) = open("series-conflict").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let ids = book(&db, Who::Student(ivan.id), tomorrow(10), 3).await;
        // Разовый урок Марии на второй неделе серии вплотную к концу урока
        // (11–12): при 90 минутах второй урок серии его задел бы.
        let start = tomorrow(10).and_utc() + TimeDelta::days(7) + TimeDelta::minutes(60);
        let Booking::Added(other) = db
            .add_lessons(
                Who::Student(maria.id),
                &[Interval::new(start, start + TimeDelta::minutes(60))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        // Занят хотя бы один урок серии: отказ всей правки, ничего не записано.
        let refusal = Refusal::Locked("Это время занято другим уроком");
        assert_eq!(
            prepare(&config, &db, ids[0], true, 90).await.unwrap().err(),
            Some(refusal.clone())
        );
        assert_eq!(
            commit(&bot(), &config, &db, ids[0], true, 90).await.unwrap().err(),
            Some(refusal)
        );
        for id in &ids {
            let lesson = db.lesson(*id).await.unwrap().unwrap();
            assert_eq!(lesson.ends_at, lesson.starts_at + TimeDelta::minutes(60));
        }
        assert_eq!(
            db.lesson(other[0].id).await.unwrap().unwrap().ends_at,
            start + TimeDelta::minutes(60)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn series_longer_than_week_refuses() {
        let (db, path) = open("long-series").await;
        let config = config();
        let group = db.upsert_group("Python").await.unwrap();
        let ids = book(&db, Who::Group(group.id), tomorrow(10), 2).await;

        // Минуты больше недели: конец первого урока накрывает начало второго.
        // Правимые уроки исключены из занятых, поэтому это ловит отдельная проверка.
        let refusal = Refusal::Locked("Это время занято другим уроком");
        assert_eq!(
            prepare(&config, &db, ids[0], true, 10081).await.unwrap().err(),
            Some(refusal.clone())
        );
        assert_eq!(
            commit(&bot(), &config, &db, ids[0], true, 10081).await.unwrap().err(),
            Some(refusal)
        );
        // Ровно неделя — граница полуинтервала: конец совпадает со следующим
        // началом и не считается занятым.
        assert!(prepare(&config, &db, ids[0], true, 10080).await.unwrap().is_ok());
        for id in &ids {
            let lesson = db.lesson(*id).await.unwrap().unwrap();
            assert_eq!(lesson.ends_at, lesson.starts_at + TimeDelta::minutes(60));
        }
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn double_press_refuses_same_duration() {
        let (db, path) = open("double").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];

        commit(&bot(), &config, &db, id, false, 90).await.unwrap().ok().unwrap();
        // Повторное нажатие: prepare перечитывает урок и видит новую длительность.
        assert_eq!(
            commit(&bot(), &config, &db, id, false, 90).await.unwrap().err(),
            Some(Refusal::Locked("Урок уже такой длительности"))
        );
        // Другая длительность — новая правка поверх изменённого урока.
        let changed = commit(&bot(), &config, &db, id, false, 120)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(changed.lesson_ids, [id]);
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().ends_at,
            tomorrow(10).and_utc() + TimeDelta::minutes(120)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn write_maps_conflicts_and_stale() {
        let (db, path) = open("write").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        let maria_id = book(&db, Who::Student(maria.id), tomorrow(11), 1).await[0];

        // Цель собрана до проверок: write сам отказывает занятым временем.
        let target = moving::target(&config, &db, id, false).await.unwrap().ok().unwrap();
        assert_eq!(
            write(&db, &target, TimeDelta::minutes(90)).await.unwrap().err(),
            Some(Refusal::Changed)
        );
        // Конец изменился после сбора цели (укорочение — свободно):
        // оптимистическая блокировка по старому концу даёт Stale.
        db.set_lesson_ends(&[LessonEnd {
            lesson_id: id,
            starts_at: target.lesson.starts_at,
            old_end: target.lesson.ends_at,
            new_end: target.lesson.ends_at - TimeDelta::minutes(15),
        }])
        .await
        .unwrap();
        // Сосед больше не занимает время: иначе повторная проверка занятости
        // вернула бы Conflicts раньше, чем блокировка дошла бы до Stale.
        db.cancel_lesson(maria_id).await.unwrap();
        assert_eq!(
            write(&db, &target, TimeDelta::minutes(90)).await.unwrap().err(),
            Some(Refusal::Locked("Урок уже изменён или отменён"))
        );
        // Отменённый урок — тот же отказ.
        db.cancel_lesson(id).await.unwrap();
        assert_eq!(
            write(&db, &target, TimeDelta::minutes(90)).await.unwrap().err(),
            Some(Refusal::Locked("Урок уже изменён или отменён"))
        );
        let _ = std::fs::remove_file(&path);
    }
}