//! Ежедневная сводка репетитору в `DIGEST_TIME`: уроки дня и сколько к каждому
//! прикреплено материалов, чтобы заранее видеть, к чему ещё не готов.
//!
//! В сводку также входит блок ДЗ: уроки со сроком в этот день или уже
//! просроченным и не сдавшими учениками; если уроков нет, но есть ДЗ, сводка
//! всё равно отправляется.
//!
//! Если сводка приходит до конца рабочего дня (`WORK_END`), она про сегодня,
//! иначе — про завтра: вечерняя сводка нужна, чтобы подготовиться к следующему дню.

use crate::bot::keyboards::button;
use crate::callback::Action;
use crate::config::{Config, Configs};
use crate::db::Db;
use crate::jobs;
use crate::service::homework;
use crate::{notify, text};
use anyhow::Result;
use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};
use std::{sync::Arc, time::Duration};
use teloxide::{prelude::*, types::InlineKeyboardMarkup};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Фоновая задача. Без `DIGEST_TIME` сводка выключена, но цикл продолжает работать
/// и ждёт, пока её включат в настройках.
pub async fn run(bot: Bot, configs: Arc<Configs>, db: Db) {
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(err) = tick(&bot, &configs, &db).await {
            log::error!("Не удалось отправить сводку: {err:#}");
        }
    }
}

/// Один проход по кабинетам. Время сводки читается из настроек кабинета на каждом
/// тике: включение из настроек работает без перезапуска. Ошибка кабинета
/// логируется и не мешает другим; ошибка списка кабинетов общая для тика.
pub(crate) async fn tick(bot: &Bot, configs: &Configs, db: &Db) -> Result<()> {
    for scope in jobs::scopes(configs, db).await? {
        let Some(at) = scope.config.behavior().digest_time else {
            continue;
        };
        if let Err(err) = send_due(bot, &scope.config, &scope.db, at).await {
            log::error!("Не удалось отправить сводку кабинету {}: {err:#}", scope.tutor);
        }
    }
    Ok(())
}

async fn send_due(bot: &Bot, config: &Config, db: &Db, at: NaiveTime) -> Result<()> {
    let behavior = config.behavior();
    let now_utc = behavior.now().with_timezone(&Utc);
    let now = now_utc.with_timezone(&behavior.timezone).naive_local();
    if now.time() < at {
        return Ok(());
    }
    // Сначала отметка, потом отправка, как у напоминаний: при сбое базы лучше
    // пропустить сводку, чем слать её каждую минуту.
    if !db.mark_digest(now.date()).await? {
        return Ok(());
    }
    let day = digest_day(now.date(), at, behavior.day_end);
    // Бот лежал весь рабочий день: сводка про уже прошедший день не нужна.
    if day == now.date() && now.time() >= behavior.day_end {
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
        .filter(|l| behavior.local(l.starts_at).date() == day)
        .collect();

    let mut items = Vec::new();
    let mut rows = Vec::new();
    for lesson in &lessons {
        let start = behavior.local(lesson.starts_at);
        let materials = db.material_count(lesson.id).await?;
        items.push(DigestItem {
            start,
            student: &lesson.title,
            materials,
        });
        rows.push(vec![button(
            format!("{} {}", text::time(start), lesson.title),
            Action::OpenLesson {
                lesson_id: lesson.id,
            },
        )]);
    }
    // Блок ДЗ: срок в этот день или уже просрочен. Просроченные, где сдали все,
    // не показываем; сегодняшний срок со всеми сдачами — «сдали все».
    let mut homework_items = Vec::new();
    for hw in db
        .homework_due_between(
            from.and_utc() - TimeDelta::days(1),
            to.and_utc() + TimeDelta::days(1),
            now_utc,
        )
        .await?
    {
        let Some(due) = hw.due else { continue };
        let overdue = due < now_utc;
        // Запас в день мог захватить соседние даты: оставляем только срок дня или просрочку.
        if !overdue && behavior.local(due).date() != day {
            continue;
        }
        let Some(status) = homework::status(config, db, hw.lesson_id).await? else {
            continue;
        };
        if overdue && status.submitted == status.total {
            continue;
        }
        homework_items.push(DigestHomework {
            title: hw.title,
            due: behavior.local(due),
            names: status
                .students
                .iter()
                .filter(|s| s.submitted_at.is_none())
                .map(|s| s.name.clone())
                .collect(),
        });
    }
    // В день без уроков и без ДЗ сводка была бы лишним сообщением.
    if items.is_empty() && homework_items.is_empty() {
        return Ok(());
    }
    let digest = digest_text(day, day == now.date(), &items, &homework_items);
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

/// Строка блока ДЗ сводки: `names` пуст — сдали все (так показываем только срок
/// сегодня; просроченные, где сдали все, в блок не попадают).
struct DigestHomework {
    title: String,
    due: NaiveDateTime,
    names: Vec<String>,
}

/// «Сводка на сегодня, вторник, 3.11: 2 урока», затем строка на урок, затем блок ДЗ:
/// строка на урок со сроком в этот день или просроченным.
fn digest_text(
    day: NaiveDate,
    today: bool,
    items: &[DigestItem],
    homework: &[DigestHomework],
) -> String {
    let when = if today {
        "сегодня"
    } else {
        "завтра"
    };
    let lessons_part = if items.is_empty() {
        "уроков нет".to_string()
    } else {
        text::count(items.len(), ["урок", "урока", "уроков"])
    };
    let mut lines = vec![format!(
        "Сводка на {when}, {}, {}: {lessons_part}",
        text::weekday_name(day.weekday()),
        text::date(day),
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
    if !homework.is_empty() {
        lines.push("📝 ДЗ:".to_string());
        for hw in homework {
            let tail = if hw.names.is_empty() {
                "сдали все".to_string()
            } else {
                format!("не сдали: {}", hw.names.join(", "))
            };
            lines.push(format!("{} — ⏰ {} — {tail}", hw.title, text::moment(hw.due)));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{MaterialKind, Student, User, Who};
    use crate::schedule::Interval;
    use crate::web::testing;
    use chrono::SubsecRound;
    use std::sync::Mutex;

    fn t(s: &str) -> NaiveTime {
        NaiveTime::parse_from_str(s, "%H:%M").unwrap()
    }

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-digest-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    async fn pupil(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User {
            id: user_id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    /// Урок на час от `start` (пояс тестов UTC, поэтому and_utc корректен).
    async fn lesson(db: &Db, who: Who, start: NaiveDateTime) -> i64 {
        let slot: UtcInterval =
            Interval::new(start.and_utc(), start.and_utc() + TimeDelta::hours(1));
        let Booking::Added(lessons) = db.add_lessons(who, &[slot]).await.unwrap() else {
            panic!("свободное время должно записаться");
        };
        lessons[0].id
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
            digest_text(day, true, &items, &[]),
            "Сводка на сегодня, вторник, 3.11: 2 урока\n\
             10:00 Иван — 📎 2\n\
             14:00 Маша — без материалов\n\
             Без материалов: 1 из 2"
        );
        assert_eq!(
            digest_text(day, false, &items[..1], &[]),
            "Сводка на завтра, вторник, 3.11: 1 урок\n10:00 Иван — 📎 2"
        );
    }

    #[test]
    fn text_homework_block_after_lessons_and_footer() {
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
        let homework = [
            DigestHomework {
                title: "Иван".into(),
                due: day.and_time(t("18:00")),
                names: vec!["Иван".into()],
            },
            DigestHomework {
                title: "Маша".into(),
                due: day.and_time(t("20:00")),
                names: vec![],
            },
            DigestHomework {
                title: "Пётр".into(),
                due: date("2026-11-02").and_time(t("18:00")),
                names: vec!["Пётр".into(), "Сидор".into()],
            },
        ];
        assert_eq!(
            digest_text(day, true, &items, &homework),
            "Сводка на сегодня, вторник, 3.11: 2 урока\n\
             10:00 Иван — 📎 2\n\
             14:00 Маша — без материалов\n\
             Без материалов: 1 из 2\n\
             📝 ДЗ:\n\
             Иван — ⏰ вторник, 3.11 в 18:00 — не сдали: Иван\n\
             Маша — ⏰ вторник, 3.11 в 20:00 — сдали все\n\
             Пётр — ⏰ понедельник, 2.11 в 18:00 — не сдали: Пётр, Сидор"
        );
    }

    #[test]
    fn text_homework_only_without_lessons() {
        let day = date("2026-11-03");
        let homework = [DigestHomework {
            title: "Иван".into(),
            due: day.and_time(t("18:00")),
            names: vec!["Иван".into()],
        }];
        assert_eq!(
            digest_text(day, true, &[], &homework),
            "Сводка на сегодня, вторник, 3.11: уроков нет\n\
             📝 ДЗ:\n\
             Иван — ⏰ вторник, 3.11 в 18:00 — не сдали: Иван"
        );
        // Оба списка пусты: только заголовок (send_due в таком случае ничего не шлёт).
        assert_eq!(
            digest_text(day, true, &[], &[]),
            "Сводка на сегодня, вторник, 3.11: уроков нет"
        );
    }

    #[tokio::test]
    async fn homework_only_day_sends_digest() {
        let (db, path) = open("homework-only").await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = Utc::now().trunc_subsecs(0);
        // day_end == at == 00:00: сводка всегда «про завтра» при любом часе запуска.
        let config = testing::config().with_behavior(|b| b.day_end = t("00:00"));
        let at = t("00:00");
        let day = now.date_naive() + TimeDelta::days(1);

        let ivan = pupil(&db, 10, "Иван").await;
        // Урок в прошлом, срок ДЗ — завтра: уроков в сводке нет, блок ДЗ есть.
        let past = lesson(
            &db,
            Who::Student(ivan.id),
            (now - TimeDelta::days(1)).date_naive().and_time(t("10:00")),
        )
        .await;
        db.add_homework(past, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(past, Some(day.and_time(t("18:00")).and_utc()))
            .await
            .unwrap();

        send_due(&bot, &config, &db, at).await.unwrap();
        let expected = format!(
            "Сводка на завтра, {}, {}: уроков нет\n📝 ДЗ:\nИван — ⏰ {} — не сдали: Иван",
            text::weekday_name(day.weekday()),
            text::date(day),
            text::moment(day.and_time(t("18:00"))),
        );
        assert_eq!(testing::sent(&log), vec![(1, expected.clone())]);
        assert!(log.lock().unwrap()[0]["reply_markup"]["inline_keyboard"]
            .as_array()
            .unwrap()
            .is_empty());

        // Отметка потреблена до отправки: повторный проход ничего не шлёт.
        send_due(&bot, &config, &db, at).await.unwrap();
        assert_eq!(testing::sent(&log), vec![(1, expected)]);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn empty_day_sends_nothing() {
        let (db, path) = open("empty-day").await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = Utc::now().trunc_subsecs(0);
        let config = testing::config().with_behavior(|b| b.day_end = t("00:00"));
        let at = t("00:00");
        let day = now.date_naive() + TimeDelta::days(1);

        let ivan = pupil(&db, 10, "Иван").await;
        // ДЗ без срока в выборку не попадает.
        let no_due = lesson(
            &db,
            Who::Student(ivan.id),
            (now - TimeDelta::days(1)).date_naive().and_time(t("10:00")),
        )
        .await;
        db.add_homework(no_due, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        // Срок послезавтра: внутри расширенного окна, но не срок дня и не просрочка —
        // его должен отсечь фильтр по местной дате.
        let far = lesson(
            &db,
            Who::Student(ivan.id),
            (now - TimeDelta::days(2)).date_naive().and_time(t("10:00")),
        )
        .await;
        db.add_homework(far, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(
            far,
            Some((day + TimeDelta::days(1)).and_time(t("12:00")).and_utc()),
        )
        .await
        .unwrap();

        send_due(&bot, &config, &db, at).await.unwrap();
        assert!(testing::sent(&log).is_empty());
        // Пустой день всё равно потребляет отметку.
        assert!(!db.mark_digest(now.date_naive()).await.unwrap());
        send_due(&bot, &config, &db, at).await.unwrap();
        assert!(testing::sent(&log).is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_block_filters_and_names() {
        let (db, path) = open("filters-names").await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let now = Utc::now().trunc_subsecs(0);
        let config = testing::config().with_behavior(|b| b.day_end = t("00:00"));
        let at = t("00:00");
        let day = now.date_naive() + TimeDelta::days(1);

        let ivan = pupil(&db, 10, "Иван").await;
        let petr = pupil(&db, 11, "Пётр").await;
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        db.toggle_member(g.id, petr.id).await.unwrap();

        // Восемь уроков завтра с шагом в час, без пересечений.
        let start = day.and_time(t("10:00"));
        let group_partial = lesson(&db, Who::Group(g.id), start).await;
        let solo_all = lesson(&db, Who::Student(ivan.id), start + TimeDelta::hours(1)).await;
        let overdue_partial = lesson(&db, Who::Student(petr.id), start + TimeDelta::hours(2)).await;
        let overdue_all = lesson(&db, Who::Student(ivan.id), start + TimeDelta::hours(3)).await;
        let future = lesson(&db, Who::Student(petr.id), start + TimeDelta::hours(4)).await;
        let no_due = lesson(&db, Who::Student(ivan.id), start + TimeDelta::hours(5)).await;
        let cancelled = lesson(&db, Who::Student(petr.id), start + TimeDelta::hours(6)).await;
        let no_hw = lesson(&db, Who::Student(ivan.id), start + TimeDelta::hours(7)).await;

        // Групповой урок: сдал только Иван, материал есть.
        db.add_homework(group_partial, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(group_partial, Some(day.and_time(t("18:00")).and_utc()))
            .await
            .unwrap();
        db.mark_submitted(group_partial, ivan.id, now).await.unwrap();
        db.add_material(group_partial, MaterialKind::Text, None, None, Some("Материал"), now)
            .await
            .unwrap();
        // Одиночный урок: сдал единственный ученик — «сдали все».
        db.add_homework(solo_all, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(solo_all, Some(day.and_time(t("19:00")).and_utc()))
            .await
            .unwrap();
        db.mark_submitted(solo_all, ivan.id, now).await.unwrap();
        // Просрочен без сдач — показываем.
        db.add_homework(overdue_partial, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(overdue_partial, Some(now - TimeDelta::hours(2)))
            .await
            .unwrap();
        // Просрочен, но сдали все — в блок не попадает.
        db.add_homework(overdue_all, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(overdue_all, Some(now - TimeDelta::hours(3)))
            .await
            .unwrap();
        db.mark_submitted(overdue_all, ivan.id, now).await.unwrap();
        // Срок послезавтра — за окном дня.
        db.add_homework(future, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(
            future,
            Some((day + TimeDelta::days(1)).and_time(t("12:00")).and_utc()),
        )
        .await
        .unwrap();
        // ДЗ без срока.
        db.add_homework(no_due, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        // Отменённый урок: нет ни в списке уроков, ни в блоке ДЗ.
        db.add_homework(cancelled, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(cancelled, Some(day.and_time(t("18:00")).and_utc()))
            .await
            .unwrap();
        db.cancel_lesson(cancelled).await.unwrap();
        // Срок есть, задания нет: урок в списке, но не в блоке ДЗ.
        db.set_homework_due(no_hw, Some(day.and_time(t("18:00")).and_utc()))
            .await
            .unwrap();

        send_due(&bot, &config, &db, at).await.unwrap();
        let expected = format!(
            "Сводка на завтра, {}, {}: 7 уроков\n\
             10:00 👥 Python — 📎 1\n\
             11:00 Иван — без материалов\n\
             12:00 Пётр — без материалов\n\
             13:00 Иван — без материалов\n\
             14:00 Пётр — без материалов\n\
             15:00 Иван — без материалов\n\
             17:00 Иван — без материалов\n\
             Без материалов: 6 из 7\n\
             📝 ДЗ:\n\
             Пётр — ⏰ {} — не сдали: Пётр\n\
             👥 Python — ⏰ {} — не сдали: Пётр\n\
             Иван — ⏰ {} — сдали все",
            text::weekday_name(day.weekday()),
            text::date(day),
            text::moment((now - TimeDelta::hours(2)).naive_utc()),
            text::moment(day.and_time(t("18:00"))),
            text::moment(day.and_time(t("19:00"))),
        );
        assert_eq!(testing::sent(&log), vec![(1, expected.clone())]);
        // Кнопки только у уроков дня, по времени начала; отменённого нет.
        {
            let sent = log.lock().unwrap();
            let rows = sent[0]["reply_markup"]["inline_keyboard"].as_array().unwrap();
            let ids = [
                group_partial,
                solo_all,
                overdue_partial,
                overdue_all,
                future,
                no_due,
                no_hw,
            ];
            let labels = [
                "10:00 👥 Python",
                "11:00 Иван",
                "12:00 Пётр",
                "13:00 Иван",
                "14:00 Пётр",
                "15:00 Иван",
                "17:00 Иван",
            ];
            assert_eq!(rows.len(), ids.len());
            for ((row, id), label) in rows.iter().zip(ids).zip(labels) {
                assert_eq!(row[0]["callback_data"].as_str().unwrap(), format!("ls:{id}"));
                assert_eq!(row[0]["text"].as_str().unwrap(), label);
            }
        }

        // Повторный проход: отметка уже потреблена.
        send_due(&bot, &config, &db, at).await.unwrap();
        assert_eq!(testing::sent(&log), vec![(1, expected)]);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tick_reads_digest_time_from_stored_settings() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        // В конфиге `main` сводка выключена: отметку дня может снять только
        // сохранённое время кабинета.
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("tick-digest").await;
        db.bootstrap_owner(1).await.unwrap();
        // Строка настроек как в бою: env задаёт все три списка, пустая колонка
        // списка не читается обратно (`BehaviorSettings::from_row` — ошибка).
        db.ensure_app_settings(
            &BehaviorSettings {
                digest_time: Some(NaiveTime::from_hms_opt(0, 0, 0).unwrap()),
                reminders: vec![5, 30, 1440],
                payment_reminders: vec![1, 3],
                homework_reminders: vec![3, 24],
                ..BehaviorSettings::test_default()
            }
            .to_row(),
        )
        .await
        .unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        // Отметка дня уже снята тиком; пустой день сообщения не отправляет.
        assert!(!db.mark_digest(Utc::now().date_naive()).await.unwrap());
        assert!(testing::sent(&log).is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn two_tutors_get_their_own_digest() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("two-tutors-digest").await;
        testing::two_tutors(&db, 1, 2).await;
        // Публикуем снимок в обход проверки строки: `day_end == at == 00:00`
        // делает сводку «про завтра» в любой час, а сохранённая строка требует
        // `day_start < day_end`.
        let behavior = BehaviorSettings {
            digest_time: Some(t("00:00")),
            day_end: t("00:00"),
            reminders: vec![5, 30, 1440],
            payment_reminders: vec![1, 3],
            homework_reminders: vec![3, 24],
            ..BehaviorSettings::test_default()
        };
        configs.store(1, behavior.clone());
        configs.store(2, behavior);
        let today = Utc::now().date_naive();
        let tomorrow = today + TimeDelta::days(1);

        let ivan = pupil(&db.scoped(1), 10, "Иван").await;
        lesson(
            &db.scoped(1),
            Who::Student(ivan.id),
            tomorrow.and_hms_opt(10, 0, 0).unwrap(),
        )
        .await;
        let maria = pupil(&db.scoped(2), 20, "Мария").await;
        lesson(
            &db.scoped(2),
            Who::Student(maria.id),
            tomorrow.and_hms_opt(10, 0, 0).unwrap(),
        )
        .await;

        tick(&bot, &configs, &db).await.unwrap();
        let sent = testing::sent(&log);
        assert_eq!(
            sent.iter().map(|(chat, _)| *chat).collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(sent[0].1.contains("Иван"));
        assert!(!sent[0].1.contains("Мария"));
        assert!(sent[1].1.contains("Мария"));
        assert!(!sent[1].1.contains("Иван"));

        // Повторный проход: отметка дня у каждого кабинета уже стоит.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 2);
        // Отметки — по строке на кабинет за день запуска, а не за день сводки.
        for owner in [1, 2] {
            assert_eq!(
                db.scalar_test_sql(&format!(
                    "SELECT COUNT(*) FROM digests_sent WHERE owner_id = {owner} AND day = '{}'",
                    today.format("%Y-%m-%d")
                ))
                .await
                .unwrap(),
                1
            );
        }
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM digests_sent").await.unwrap(),
            2
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
