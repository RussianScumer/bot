//! Напоминания ученику о несданном ДЗ: за сроки из `HOMEWORK_REMINDER_HOURS`,
//! и уведомление репетитору об истёкшем сроке.
//!
//! Раз в 15 минут бот смотрит уроки с заданием и сроком, у которых ещё нет сдачи,
//! и отправляет ученику самое близкое к сроку напоминание, которое ещё не уходило
//! (родителям — тот же текст без кнопок). Что отправлено, хранится в базе, поэтому
//! после перезапуска напоминания не дублируются, а пропущенные за время простоя
//! сводятся к одному, самому свежему. Когда срок прошёл, репетитор получает одно
//! уведомление на урок со списком не сдавших; если сдали все — отметка ставится молча.

use crate::bot::keyboards::button;
use crate::callback::Action;
use crate::config::{Config, Configs};
use crate::db::Db;
use crate::jobs;
use crate::rich::{self, Notice};
use crate::service::homework;
use crate::{notify, text};
use anyhow::Result;
use chrono::{DateTime, NaiveDateTime, Utc};
use chrono_tz::Tz;
use std::{sync::Arc, time::Duration};
use teloxide::{prelude::*, types::InlineKeyboardMarkup};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);

/// Фоновая задача, работает, пока работает бот.
pub async fn run(bot: Bot, configs: Arc<Configs>, db: Db) {
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(err) = tick(&bot, &configs, &db).await {
            log::error!("Не удалось разослать напоминания о ДЗ: {err:#}");
        }
    }
}

/// Один проход по кабинетам. Ошибка кабинета логируется и не мешает другим;
/// ошибка списка кабинетов общая для тика.
pub(crate) async fn tick(bot: &Bot, configs: &Configs, db: &Db) -> Result<()> {
    for scope in jobs::scopes(configs, db).await? {
        if let Err(err) = send_due(bot, &scope.config, &scope.db).await {
            log::error!(
                "Не удалось разослать напоминания о ДЗ кабинету {}: {err:#}",
                scope.tutor
            );
        }
    }
    Ok(())
}

async fn send_due(bot: &Bot, config: &Config, db: &Db) -> Result<()> {
    let behavior = config.behavior();
    let now = behavior.now().with_timezone(&Utc);
    // Напоминания ученикам (и родителям) о несданном ДЗ.
    if let Some(&longest) = behavior.homework_reminders.last() {
        for reminder in db.homework_reminders_due(now, longest).await? {
            let left_hours = (reminder.due - now).num_hours();
            let Some(hours) =
                due_reminder(&behavior.homework_reminders, left_hours, reminder.sent_hours)
            else {
                continue;
            };
            // Сначала отметка, потом отправка: если база недоступна, лучше не отправить,
            // чем слать одно и то же напоминание каждые 15 минут. Отправляем, только
            // если отметка этого кабинета действительно записана: чужая строка с тем
            // же глобальным ключом не должна стать поводом для повторной отправки.
            if !db
                .mark_homework_reminded(reminder.lesson_id, reminder.student_id, hours)
                .await?
            {
                continue;
            }
            // Срок уже прошёл — текст «истёк». Сравниваем точно: num_hours() округляет
            // к нулю, и первые 59 минут просрочки дали бы left_hours == 0.
            let overdue = reminder.due <= now;
            let message = reminder_text(
                reminder.starts_at,
                reminder.due,
                overdue,
                behavior.timezone,
            );
            // Только ученику; без Telegram (user_id < 0) notify::send молча пропускает.
            notify::send(bot, reminder.user_id, message.clone()).await;
            // Родителям — тот же текст, без кнопок.
            notify::send_all(bot, &db.parents_of_student(reminder.student_id).await?, &message)
                .await;
        }
    }
    // Уведомление репетитору о просрочке — раз на урок, после ученических напоминаний.
    // От списка окон ученика не зависит: пустой список отключает только напоминания ученику.
    for overdue in db.homework_overdue_due(now).await? {
        // Сначала отметка, потом отправка; повторная отметка — урок уже уведомлён.
        if !db.mark_homework_overdue(overdue.lesson_id, now).await? {
            continue;
        }
        // Все сдали до срока: отметка есть, сообщения нет.
        if overdue.not_submitted == 0 {
            continue;
        }
        let names = homework::status(config, db, overdue.lesson_id)
            .await?
            .map(|s| {
                s.students
                    .iter()
                    .filter(|st| st.submitted_at.is_none())
                    .map(|st| st.name.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        let message = overdue_text(behavior.local(overdue.starts_at), &names);
        let keyboard = InlineKeyboardMarkup::new([vec![button(
            "Открыть урок",
            Action::OpenLesson { lesson_id: overdue.lesson_id },
        )]]);
        notify::send_with(bot, config.id, message, keyboard).await;
    }
    Ok(())
}

/// Какое напоминание отправить, если до срока осталось `left_hours` часов: самое
/// близкое к сроку из `hours` (часы по возрастанию), в чьё окно ДЗ уже попало.
/// `None`, если ещё не попало ни в одно окно или это напоминание (или более близкое)
/// уже ушло. Просроченные (`left_hours < 0`) попадают в самое маленькое окно.
fn due_reminder(hours: &[u64], left_hours: i64, sent_hours: Option<i64>) -> Option<u64> {
    // Значение вне i64 заведомо больше любого оставшегося срока: такое окно не
    // срабатывает, а не превращается в отрицательное сравнение.
    let due = *hours
        .iter()
        .find(|&&h| i64::try_from(h).is_ok_and(|h| left_hours <= h))?;
    let due_i64 = i64::try_from(due).ok()?;
    match sent_hours {
        Some(sent) if sent <= due_i64 => None,
        _ => Some(due),
    }
}

/// Текст напоминания ученику: до срока — «сдать до …», после — «срок истёк».
/// В `plain` время в поясе `tz`; в `html` оба момента в `<tg-time>`, чтобы клиент
/// показал их в поясе читателя, а клиент без поддержки — `plain`.
fn reminder_text(lesson: DateTime<Utc>, due: DateTime<Utc>, overdue: bool, tz: Tz) -> Notice {
    let lesson_moment = text::moment(lesson.with_timezone(&tz).naive_local());
    let due_moment = text::moment(due.with_timezone(&tz).naive_local());
    if overdue {
        Notice::rich(
            format!(
                "📝 Срок ДЗ к уроку {lesson_moment} истёк ({due_moment}). Работа ещё не сдана."
            ),
            format!(
                "📝 Срок ДЗ к уроку {} истёк ({}). Работа ещё не сдана.",
                rich::tag(lesson, rich::FORMAT_WEEKDAY_TIME, &lesson_moment),
                rich::tag(due, rich::FORMAT_WEEKDAY_TIME, &due_moment),
            ),
        )
    } else {
        Notice::rich(
            format!("📝 ДЗ к уроку {lesson_moment}: сдать до {due_moment}"),
            format!(
                "📝 ДЗ к уроку {}: сдать до {}",
                rich::tag(lesson, rich::FORMAT_WEEKDAY_TIME, &lesson_moment),
                rich::tag(due, rich::FORMAT_WEEKDAY_TIME, &due_moment),
            ),
        )
    }
}

/// Текст уведомления репетитору о просрочке ДЗ урока.
fn overdue_text(lesson: NaiveDateTime, names: &str) -> String {
    format!("Срок ДЗ к уроку {} истёк. Не сдали: {names}", text::moment(lesson))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{MaterialKind, Student, User, Who};
    use crate::schedule::Interval;
    use crate::web::testing;
    use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
    use std::sync::Mutex;

    const HOURS: [u64; 2] = [3, 24];

    fn due(left_hours: i64, sent_hours: Option<i64>) -> Option<u64> {
        due_reminder(&HOURS, left_hours, sent_hours)
    }

    fn dt(s: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap().and_utc()
    }

    #[test]
    fn each_window_fires_once() {
        // Дальше суток: рано. Пустой список — напоминаний нет.
        assert_eq!(due(25, None), None);
        assert_eq!(due_reminder(&[], 0, None), None);
        // Сутки: окно «за 24», потом до окна «за 3» тишина.
        assert_eq!(due(24, None), Some(24));
        assert_eq!(due(10, Some(24)), None);
        // Три часа: окно «за 3», потом тишина, включая срок в срок и просрочку.
        assert_eq!(due(3, Some(24)), Some(3));
        assert_eq!(due(2, Some(3)), None);
        assert_eq!(due(0, Some(3)), None);
        assert_eq!(due(-5, Some(3)), None);
    }

    #[test]
    fn extreme_window_does_not_panic() {
        assert_eq!(due_reminder(&[u64::MAX], 0, None), None);
        assert_eq!(due_reminder(&[1, u64::MAX], 2, None), None);
    }

    #[tokio::test]
    async fn extreme_max_hours_is_an_error_not_a_panic() {
        let (db, path) = open("extreme-hours").await;

        assert!(
            db.homework_reminders_due(Utc::now().trunc_subsecs(0), u64::MAX)
                .await
                .is_err()
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missed_and_overdue_collapse_to_the_closest_window() {
        // ДЗ задали внутри окна или бот лежал: только ближайшее окно.
        assert_eq!(due(10, None), Some(24));
        assert_eq!(due(0, None), Some(3));
        // Просроченное ДЗ: самое маленькое окно, один раз.
        assert_eq!(due(-10, None), Some(3));
        // Ушло «за 24», ДЗ просрочено: «за 3» ещё не уходило — отправится.
        assert_eq!(due(-10, Some(24)), Some(3));
    }

    #[test]
    fn text_templates() {
        let lesson = dt("2026-11-03 17:00:00");
        let due = dt("2026-11-04 12:00:00");
        assert_eq!(
            reminder_text(lesson, due, false, chrono_tz::UTC).plain,
            "📝 ДЗ к уроку вторник, 3.11 в 17:00: сдать до среда, 4.11 в 12:00"
        );
        assert_eq!(
            reminder_text(lesson, due, true, chrono_tz::UTC).plain,
            "📝 Срок ДЗ к уроку вторник, 3.11 в 17:00 истёк (среда, 4.11 в 12:00). Работа ещё не сдана."
        );
        assert_eq!(
            overdue_text(lesson.naive_utc(), "Иван, Мария"),
            "Срок ДЗ к уроку вторник, 3.11 в 17:00 истёк. Не сдали: Иван, Мария"
        );
    }

    #[test]
    fn html_templates() {
        let lesson = dt("2026-11-03 17:00:00");
        let due = dt("2026-11-04 12:00:00");

        // До срока: оба момента — теги, эмодзи и двоеточие вне тегов.
        let ahead = reminder_text(lesson, due, false, chrono_tz::UTC);
        assert_eq!(
            ahead.plain,
            "📝 ДЗ к уроку вторник, 3.11 в 17:00: сдать до среда, 4.11 в 12:00"
        );
        assert_eq!(
            ahead.html.as_deref(),
            Some(
                "📝 ДЗ к уроку <tg-time unix=\"1793725200\" format=\"wt\">вторник, 3.11 в 17:00</tg-time>: сдать до <tg-time unix=\"1793793600\" format=\"wt\">среда, 4.11 в 12:00</tg-time>"
            )
        );

        // Срок истёк: те же теги, скобки и хвост вне их.
        let late = reminder_text(lesson, due, true, chrono_tz::UTC);
        assert_eq!(
            late.plain,
            "📝 Срок ДЗ к уроку вторник, 3.11 в 17:00 истёк (среда, 4.11 в 12:00). Работа ещё не сдана."
        );
        assert_eq!(
            late.html.as_deref(),
            Some(
                "📝 Срок ДЗ к уроку <tg-time unix=\"1793725200\" format=\"wt\">вторник, 3.11 в 17:00</tg-time> истёк (<tg-time unix=\"1793793600\" format=\"wt\">среда, 4.11 в 12:00</tg-time>). Работа ещё не сдана."
            )
        );

        // Пояс получателя: в Москве (UTC+3) 20:00 и 15:00, unix тот же.
        let moscow = reminder_text(lesson, due, false, chrono_tz::Europe::Moscow);
        assert_eq!(
            moscow.plain,
            "📝 ДЗ к уроку вторник, 3.11 в 20:00: сдать до среда, 4.11 в 15:00"
        );
        assert_eq!(
            moscow.html.as_deref(),
            Some(
                "📝 ДЗ к уроку <tg-time unix=\"1793725200\" format=\"wt\">вторник, 3.11 в 20:00</tg-time>: сдать до <tg-time unix=\"1793793600\" format=\"wt\">среда, 4.11 в 15:00</tg-time>"
            )
        );
    }

    async fn pupil(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User { id: user_id, username: None, name: name.to_string() })
            .await
            .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-hwremind-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        (db, path)
    }

    /// Урок со стартом через `start_h` часов от `now` (интервалы не пересекаются).
    async fn lesson(db: &Db, who: Who, now: DateTime<Utc>, start_h: i64) -> i64 {
        let start = now + TimeDelta::hours(start_h);
        let interval: UtcInterval = Interval::new(start, start + TimeDelta::hours(1));
        let Booking::Added(lessons) = db.add_lessons(who, &[interval]).await.unwrap() else {
            panic!("свободное время должно записаться");
        };
        lessons[0].id
    }

    fn sent_hours(rows: &[crate::models::HomeworkReminder], lesson_id: i64) -> Option<i64> {
        rows.iter().find(|r| r.lesson_id == lesson_id).unwrap().sent_hours
    }

    #[tokio::test]
    async fn send_due_marks_once_and_stops_on_submission() {
        // Бот недоступен: отправка не удаётся, но отметка ставится ДО неё,
        // поэтому повторный проход ничего не отмечает заново.
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let config = testing::config().with_behavior(|b| b.homework_reminders = vec![3, 24]);
        let (db, path) = open("marks-once").await;
        let ivan = pupil(&db, 10, "Иван").await;
        let web = pupil(&db, -1, "Веб").await;
        let now = Utc::now().trunc_subsecs(0);

        let overdue = lesson(&db, Who::Student(ivan.id), now, 2).await;
        let soon = lesson(&db, Who::Student(ivan.id), now, 4).await;
        let near = lesson(&db, Who::Student(ivan.id), now, 6).await;
        let far = lesson(&db, Who::Student(ivan.id), now, 8).await;
        let no_hw = lesson(&db, Who::Student(ivan.id), now, 10).await;
        let no_due = lesson(&db, Who::Student(ivan.id), now, 12).await;
        let cancelled = lesson(&db, Who::Student(ivan.id), now, 14).await;
        let web_lesson = lesson(&db, Who::Student(web.id), now, 16).await;
        for id in [overdue, soon, near, far, no_due, cancelled, web_lesson] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now).await.unwrap();
        }
        db.set_homework_due(overdue, Some(now - TimeDelta::hours(1))).await.unwrap();
        db.set_homework_due(soon, Some(now + TimeDelta::hours(10))).await.unwrap();
        db.set_homework_due(near, Some(now + TimeDelta::hours(2))).await.unwrap();
        // Далёкий срок в окно не попадает; без задания, без срока и отменённый — тоже.
        db.set_homework_due(far, Some(now + TimeDelta::hours(30))).await.unwrap();
        db.set_homework_due(no_hw, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.set_homework_due(cancelled, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.cancel_lesson(cancelled).await.unwrap();
        // Ученик без Telegram: отметка ставится, отправка молча пропускается.
        db.set_homework_due(web_lesson, Some(now + TimeDelta::hours(2))).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(sent_hours(&rows, overdue), Some(3));
        assert_eq!(sent_hours(&rows, soon), Some(24));
        assert_eq!(sent_hours(&rows, near), Some(3));
        assert_eq!(sent_hours(&rows, web_lesson), Some(3));
        assert!(rows.iter().all(|r| ![far, no_hw, no_due, cancelled].contains(&r.lesson_id)));

        // Повторный проход (перезапуск): новых отметок нет.
        send_due(&bot, &config, &db).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(sent_hours(&rows, overdue), Some(3));
        assert_eq!(sent_hours(&rows, soon), Some(24));
        assert_eq!(sent_hours(&rows, near), Some(3));
        assert_eq!(sent_hours(&rows, web_lesson), Some(3));

        // Сдача останавливает напоминания: урок выпадает из выборки.
        db.mark_submitted(near, ivan.id, now).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert!(rows.iter().all(|r| r.lesson_id != near));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn overdue_notice_once_and_silent_mark() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config().with_behavior(|b| b.homework_reminders = vec![3, 24]);
        let (db, path) = open("overdue-once").await;
        let ivan = pupil(&db, 10, "Иван").await;
        let maria = pupil(&db, 20, "Мария").await;
        let now = Utc::now().trunc_subsecs(0);
        let past = now - TimeDelta::hours(1);

        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        db.toggle_member(g.id, maria.id).await.unwrap();
        // A — групповой просроченный, сдал только Иван; B — просроченный, сдан;
        // C — срок в будущем.
        let a = lesson(&db, Who::Group(g.id), now, 2).await;
        let b = lesson(&db, Who::Student(ivan.id), now, 4).await;
        let c = lesson(&db, Who::Student(ivan.id), now, 6).await;
        for id in [a, b, c] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now).await.unwrap();
        }
        db.set_homework_due(a, Some(past)).await.unwrap();
        db.set_homework_due(b, Some(past)).await.unwrap();
        db.set_homework_due(c, Some(now + TimeDelta::hours(1))).await.unwrap();
        db.mark_submitted(a, ivan.id, now).await.unwrap();
        db.mark_submitted(b, ivan.id, now).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        // A и B отмечены, C ещё не просрочен: выборка пуста.
        assert!(db.homework_overdue_due(now).await.unwrap().is_empty());
        // Репетитору ровно одно сообщение — про A, со списком не сдавших и кнопкой.
        // Ученикам ушли свои напоминания: Марии про A, Ивану про C.
        let a_start = now + TimeDelta::hours(2);
        let c_start = now + TimeDelta::hours(6);
        let tz = config.behavior().timezone;
        let maria_text = reminder_text(a_start, past, true, tz)
            .html
            .expect("напоминание ученику о ДЗ — HTML");
        let ivan_text = reminder_text(c_start, now + TimeDelta::hours(1), false, tz)
            .html
            .expect("напоминание ученику о ДЗ — HTML");
        assert_eq!(
            testing::sent(&log),
            vec![
                (20, maria_text),
                (10, ivan_text),
                (testing::TUTOR_ID, overdue_text(config.local(a_start), "Мария")),
            ]
        );
        let entries = log.lock().unwrap().clone();
        // Ученику уходит HTML: parse_mode в теле sendMessage.
        let maria = entries.iter().find(|v| v["chat_id"].as_i64() == Some(20)).unwrap();
        assert_eq!(maria["parse_mode"].as_str(), Some("HTML"));
        let tutor = entries
            .iter()
            .find(|v| v["chat_id"].as_i64() == Some(testing::TUTOR_ID))
            .unwrap();
        assert_eq!(
            tutor["reply_markup"]["inline_keyboard"][0][0]["callback_data"].as_str().unwrap(),
            format!("ls:{a}")
        );
        // Репетитору — обычный текст без parse_mode.
        assert!(tutor.get("parse_mode").is_none());

        // Повторный проход (перезапуск): новых сообщений нет, в том числе про B и C.
        let before = testing::sent(&log);
        send_due(&bot, &config, &db).await.unwrap();
        assert_eq!(testing::sent(&log), before);
        assert!(db.homework_overdue_due(now).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn reminders_duplicate_to_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config().with_behavior(|b| b.homework_reminders = vec![3, 24]);
        let (db, path) = open("parents-dup").await;
        let ivan = pupil(&db, 42, "Иван").await;
        let olga = testing::parent(&db, 55, "Ольга").await;
        db.link_child(olga.id, ivan.id).await.unwrap();
        let web = pupil(&db, -1, "Веб").await;
        let now = Utc::now().trunc_subsecs(0);

        let over = lesson(&db, Who::Student(ivan.id), now, 2).await;
        let up = lesson(&db, Who::Student(ivan.id), now, 4).await;
        let web_lesson = lesson(&db, Who::Student(web.id), now, 6).await;
        for id in [over, up, web_lesson] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now).await.unwrap();
        }
        let over_due = now - TimeDelta::hours(1);
        let up_due = now + TimeDelta::hours(2);
        db.set_homework_due(over, Some(over_due)).await.unwrap();
        db.set_homework_due(up, Some(up_due)).await.unwrap();
        db.set_homework_due(web_lesson, Some(up_due)).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        let over_start = now + TimeDelta::hours(2);
        let up_start = now + TimeDelta::hours(4);
        let tz = config.behavior().timezone;
        let over_text = reminder_text(over_start, over_due, true, tz)
            .html
            .expect("напоминание ученику о ДЗ — HTML");
        let up_text = reminder_text(up_start, up_due, false, tz)
            .html
            .expect("напоминание ученику о ДЗ — HTML");
        // Сначала просроченный урок (раньше срок), затем будущий; родителям — тот же
        // текст; в конце репетитору уведомление о просрочке. Веб-ученик (−1) пропускается.
        assert_eq!(
            testing::sent(&log),
            vec![
                (42, over_text.clone()),
                (55, over_text.clone()),
                (42, up_text.clone()),
                (55, up_text),
                (testing::TUTOR_ID, overdue_text(config.local(over_start), "Иван")),
            ]
        );
        // У родительских сообщений нет кнопок.
        let entries = log.lock().unwrap().clone();
        for parent in entries.iter().filter(|v| v["chat_id"].as_i64() == Some(55)) {
            assert!(parent.get("reply_markup").is_none());
            assert_eq!(parent["parse_mode"].as_str(), Some("HTML"));
        }
        // У репетитора — обычный текст, без parse_mode.
        let tutor = entries
            .iter()
            .find(|v| v["chat_id"].as_i64() == Some(testing::TUTOR_ID))
            .unwrap();
        assert!(tutor.get("parse_mode").is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tick_marks_once_for_the_only_tutor() {
        // Окна напоминаний есть только в сохранённой строке кабинета; в конфиге
        // `main` список пуст, поэтому отметку может поставить лишь scope.config.
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("tick-hw").await;
        db.bootstrap_owner(1).await.unwrap();
        // Строка настроек как в бою: env задаёт все три списка, пустая колонка
        // списка не читается обратно (`BehaviorSettings::from_row` — ошибка).
        db.ensure_app_settings(
            &BehaviorSettings {
                reminders: vec![5, 30, 1440],
                payment_reminders: vec![1, 3],
                homework_reminders: vec![3, 24],
                ..BehaviorSettings::test_default()
            }
            .to_row(),
        )
        .await
        .unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let now = Utc::now().trunc_subsecs(0);
        let l = lesson(&db, Who::Student(ivan.id), now, 2).await;
        db.add_homework(l, MaterialKind::Text, None, Some("ДЗ"), now).await.unwrap();
        // Срок уже прошёл: самое маленькое окно, один раз.
        db.set_homework_due(l, Some(now - TimeDelta::hours(1))).await.unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(sent_hours(&rows, l), Some(3));

        // Повторный проход (перезапуск): новых отметок нет.
        tick(&bot, &configs, &db).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(sent_hours(&rows, l), Some(3));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Отметка прежнего писателя без владельца не видна кабинету, но занимает
    /// глобальный ключ. Напоминание не уходит: локальная отметка не записана,
    /// поэтому каждый проход молчит, а не дублирует отправку.
    #[tokio::test]
    async fn mismatched_homework_mark_does_not_send() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config().with_behavior(|b| b.homework_reminders = vec![3, 24]);
        let (db, path) = open("mismatched-hw-mark").await;
        db.bootstrap_owner(1).await.unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let now = Utc::now().trunc_subsecs(0);
        let l = lesson(&db, Who::Student(ivan.id), now, 4).await;
        db.add_homework(l, MaterialKind::Text, None, Some("ДЗ"), now).await.unwrap();
        db.set_homework_due(l, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.exec_test_sql(&format!(
            "INSERT INTO homework_reminders_sent (lesson_id, student_id, hours_before)
             VALUES ({l}, {}, 3)",
            ivan.id
        ))
        .await
        .unwrap();

        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        assert!(testing::sent(&log).is_empty());
        // Повторный проход не шлёт и не трогает чужую строку.
        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        assert!(testing::sent(&log).is_empty());
        let rows = db.scoped(1).homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(sent_hours(&rows, l), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// У просрочки знак уже правильный: без записанной отметки уведомление
    /// репетитору не уходит, даже если глобальный ключ занят чужой строкой.
    #[tokio::test]
    async fn mismatched_overdue_mark_does_not_notify_tutor() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        // Список ученических окон пуст: проверяется только просрочка.
        let config = testing::config();
        let (db, path) = open("mismatched-overdue-mark").await;
        db.bootstrap_owner(1).await.unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let now = Utc::now().trunc_subsecs(0);
        let l = lesson(&db, Who::Student(ivan.id), now, 2).await;
        db.add_homework(l, MaterialKind::Text, None, Some("ДЗ"), now).await.unwrap();
        db.set_homework_due(l, Some(now - TimeDelta::hours(1))).await.unwrap();
        db.exec_test_sql(&format!(
            "INSERT INTO homework_overdue_sent (lesson_id, sent_at)
             VALUES ({l}, '2026-12-10 00:00:00')"
        ))
        .await
        .unwrap();

        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        assert!(testing::sent(&log).is_empty());
        let rows = db.scoped(1).homework_overdue_due(now).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!db.scoped(1).mark_homework_overdue(l, now).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn two_tutors_get_their_own_homework_reminders() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("two-tutors-homework").await;
        testing::two_tutors(&db, 1, 2).await;
        let now = Utc::now().trunc_subsecs(0);

        let ivan = pupil(&db.scoped(1), 10, "Иван").await;
        let lesson1 = lesson(&db.scoped(1), Who::Student(ivan.id), now, 2).await;
        db.scoped(1)
            .add_homework(lesson1, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.scoped(1)
            .set_homework_due(lesson1, Some(now + TimeDelta::hours(1)))
            .await
            .unwrap();

        let maria = pupil(&db.scoped(2), 20, "Мария").await;
        let lesson2 = lesson(&db.scoped(2), Who::Student(maria.id), now, 2).await;
        db.scoped(2)
            .add_homework(lesson2, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.scoped(2)
            .set_homework_due(lesson2, Some(now + TimeDelta::hours(1)))
            .await
            .unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        let sent = testing::sent(&log);
        assert_eq!(
            sent.iter().map(|(chat, _)| *chat).collect::<Vec<_>>(),
            vec![10, 20]
        );

        let rows1 = db.scoped(1).homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(rows1.len(), 1, "{rows1:?}");
        assert_eq!(rows1[0].lesson_id, lesson1);
        assert_eq!(sent_hours(&rows1, lesson1), Some(3));
        let rows2 = db.scoped(2).homework_reminders_due(now, 24).await.unwrap();
        assert_eq!(rows2.len(), 1, "{rows2:?}");
        assert_eq!(rows2[0].lesson_id, lesson2);
        assert_eq!(sent_hours(&rows2, lesson2), Some(3));

        // Повторный проход: отметки у каждого кабинета уже стоят.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 2);
        assert_eq!(
            db.scoped(1).homework_reminders_due(now, 24).await.unwrap()[0].sent_hours,
            Some(3)
        );
        assert_eq!(
            db.scoped(2).homework_reminders_due(now, 24).await.unwrap()[0].sent_hours,
            Some(3)
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
