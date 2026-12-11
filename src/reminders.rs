//! Напоминания ученику и репетитору перед уроком: за сроки из `REMINDER_MINUTES`.
//!
//! Раз в минуту бот смотрит ближайшие уроки и отправляет самое близкое к уроку
//! напоминание, которое ещё не уходило. Что отправлено, хранится в базе, поэтому
//! после перезапуска напоминания не дублируются, а пропущенные за время простоя
//! сводятся к одному, самому свежему.

use crate::bot::keyboards::button;
use crate::bot::stream;
use crate::callback::Action;
use crate::config::{Config, Configs};
use crate::db::Db;
use crate::jobs;
use crate::rich::{self, Notice};
use crate::{notify, text};
use anyhow::Result;
use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use std::{sync::Arc, time::Duration};
use teloxide::{prelude::*, types::InlineKeyboardMarkup};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Фоновая задача, работает, пока работает бот.
pub async fn run(bot: Bot, configs: Arc<Configs>, db: Db) {
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(err) = tick(&bot, &configs, &db).await {
            log::error!("Не удалось разослать напоминания: {err:#}");
        }
    }
}

/// Один проход по кабинетам. Ошибка кабинета логируется и не мешает другим;
/// ошибка списка кабинетов общая для тика.
pub(crate) async fn tick(bot: &Bot, configs: &Configs, db: &Db) -> Result<()> {
    for scope in jobs::scopes(configs, db).await? {
        if let Err(err) = send_due(bot, &scope.config, &scope.db).await {
            log::error!(
                "Не удалось разослать напоминания кабинету {}: {err:#}",
                scope.tutor
            );
        }
    }
    Ok(())
}

async fn send_due(bot: &Bot, config: &Config, db: &Db) -> Result<()> {
    let behavior = config.behavior();
    let Some(&longest) = behavior.reminders.last() else {
        return Ok(());
    };
    let now = behavior.now();
    let now_utc = now.with_timezone(&Utc);
    let window = reminder_window(longest)?;
    let until = now_utc.checked_add_signed(window).ok_or_else(|| {
        anyhow::anyhow!("окно REMINDER_MINUTES выходит за допустимое время: {longest}")
    })?;
    let lessons = db.upcoming_lessons(now_utc, until).await?;

    for lesson in lessons {
        let left = lesson.starts_at - now_utc;
        let Some(due) = due_reminder(&behavior.reminders, left, lesson.sent_min) else {
            continue;
        };
        // Сначала отметка, потом отправка: если база недоступна, лучше не отправить,
        // чем слать одно и то же напоминание каждую минуту. Отправляем, только если
        // отметка этого кабинета действительно записана: строка с тем же глобальным
        // ключом чужого владельца не должна стать поводом для повторной отправки.
        if !db.mark_reminded(lesson.lesson_id, due).await? {
            continue;
        }
        let when = when_notice(now_utc, lesson.starts_at, behavior.timezone);
        // Материалы уходят с первым напоминанием, а добавленные позже — со следующим.
        // Как и напоминание, сначала отметка, потом отправка.
        let materials = db.unsent_materials(lesson.lesson_id).await?;
        let attached = match materials.last() {
            Some(last) => {
                db.mark_materials_sent(lesson.lesson_id, last.id).await?;
                "\nМатериалы к уроку ниже"
            }
            None => "",
        };
        // Каждому своё сообщение: недошедшее одному не мешает другому.
        let student = when.clone().prefix("Напоминание: урок ").suffix(attached);
        for user_id in db.lesson_recipients(lesson.lesson_id).await? {
            let keyboard = student_keyboard(
                lesson.lesson_id,
                lesson.stream_url.as_deref(),
                lesson.board_url.as_deref(),
            );
            if notify::send_with(bot, user_id, student.clone(), keyboard).await {
                notify::send_materials(bot, config, user_id, lesson.lesson_id, &materials).await;
            }
        }
        let tutor = tutor_notice(&lesson.title, &when, attached);
        let keyboard = tutor_keyboard(
            lesson.lesson_id,
            lesson.stream_url.as_deref(),
            lesson.board_url.as_deref(),
        );
        if notify::send_with(bot, config.id, tutor, keyboard).await {
            notify::send_materials(bot, config, config.id, lesson.lesson_id, &materials).await;
        }
    }
    Ok(())
}

const JOIN_LABEL: &str = "🎥 Подключиться";
const BOARD_LABEL: &str = "🖼 Доска";

/// Кнопки под напоминанием ученику: сразу сказать репетитору, что не придёт,
/// и (если ссылки заданы) подключиться к трансляции и открыть доску.
fn student_keyboard(
    lesson_id: i64,
    stream_url: Option<&str>,
    board_url: Option<&str>,
) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button(
        "Не смогу прийти",
        Action::CantCome { lesson_id },
    )]];
    rows.extend(join_row(stream_url, JOIN_LABEL));
    rows.extend(join_row(board_url, BOARD_LABEL));
    InlineKeyboardMarkup::new(rows)
}

/// Кнопки под напоминанием репетитору: карточка урока и ссылки на трансляцию и доску.
fn tutor_keyboard(
    lesson_id: i64,
    stream_url: Option<&str>,
    board_url: Option<&str>,
) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button(
        "Открыть урок",
        Action::OpenLesson { lesson_id },
    )]];
    rows.extend(join_row(stream_url, JOIN_LABEL));
    rows.extend(join_row(board_url, BOARD_LABEL));
    InlineKeyboardMarkup::new(rows)
}

fn join_row(url: Option<&str>, label: &str) -> Option<Vec<teloxide::types::InlineKeyboardButton>> {
    stream::join_button(url?, label).map(|b| vec![b])
}

/// Какое напоминание отправить, если до урока осталось `left`: самое близкое к уроку
/// из `reminders` (минуты по возрастанию), в чьё окно урок уже попал. `None`, если
/// урок ещё не попал ни в одно окно или это напоминание (или более близкое) уже ушло.
fn due_reminder(reminders: &[u64], left: TimeDelta, sent_min: Option<i64>) -> Option<u64> {
    let due = *reminders
        .iter()
        .find(|&&minutes| reminder_window(minutes).is_ok_and(|window| left <= window))?;
    match sent_min {
        Some(sent) if i64::try_from(due).is_ok_and(|due| sent <= due) => None,
        _ => Some(due),
    }
}

/// Окно списка в `TimeDelta` без паники на старых или подменённых настройках:
/// значение, не помещающееся в `i64`, — ошибка кабинета, а не паника тика.
fn reminder_window(minutes: u64) -> Result<TimeDelta> {
    let minutes = i64::try_from(minutes)
        .map_err(|_| anyhow::anyhow!("REMINDER_MINUTES не помещается в длительность: {minutes}"))?;
    TimeDelta::try_minutes(minutes)
        .ok_or_else(|| anyhow::anyhow!("REMINDER_MINUTES слишком велик: {minutes}"))
}

/// Когда урок: «через 5 минут, в 17:00», «завтра в 17:00», «вторник, 3.11 в 17:00».
/// В `plain` время в поясе `tz`; в `html` тот же момент в `<tg-time>`, чтобы клиент
/// показал его в поясе читателя, а клиент без поддержки — `plain`.
fn when_notice(now: DateTime<Utc>, start: DateTime<Utc>, tz: Tz) -> Notice {
    let now_local = now.with_timezone(&tz).naive_local();
    let start_local = start.with_timezone(&tz).naive_local();
    // Проверка раз в минуту, поэтому округляем вверх: за 4 мин 30 с — «через 5 минут».
    let minutes = ((start - now).num_seconds() + 59) / 60;
    if minutes < 60 {
        let left = text::count(minutes as usize, ["минуту", "минуты", "минут"]);
        let clock = text::time(start_local);
        return Notice::rich(
            format!("через {left}, в {clock}"),
            format!(
                "через {left}, в {}",
                rich::tag(start, rich::FORMAT_TIME, &clock)
            ),
        );
    }
    let days = (start_local.date() - now_local.date()).num_days();
    let plain = match days {
        0 => format!("сегодня в {}", text::time(start_local)),
        1 => format!("завтра в {}", text::time(start_local)),
        _ => text::moment(start_local),
    };
    Notice::rich(
        plain.clone(),
        rich::tag(start, rich::FORMAT_WEEKDAY_TIME, &plain),
    )
}

/// Текст репетитору: обычный, без HTML, время в поясе репетитора — как раньше.
fn tutor_notice(title: &str, when: &Notice, attached: &str) -> Notice {
    Notice::plain(format!(
        "Напоминание: {}, урок {}{attached}",
        title, when.plain
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{Student, User, Who};
    use crate::schedule::Interval;
    use crate::web::testing;
    use chrono::{NaiveDateTime, SubsecRound};
    use std::sync::Mutex;
    use teloxide::types::InlineKeyboardButtonKind;

    const REMINDERS: [u64; 3] = [5, 30, 1440];

    fn due(left_minutes: i64, sent_min: Option<i64>) -> Option<u64> {
        due_reminder(&REMINDERS, TimeDelta::minutes(left_minutes), sent_min)
    }

    #[test]
    fn each_reminder_fires_once_in_its_window() {
        // Больше суток: рано.
        assert_eq!(due(1441, None), None);
        // Сутки: напоминание за сутки, потом до окна 30 минут тишина.
        assert_eq!(due(1440, None), Some(1440));
        assert_eq!(due(600, Some(1440)), None);
        assert_eq!(due(31, Some(1440)), None);
        // 30 минут, потом 5.
        assert_eq!(due(30, Some(1440)), Some(30));
        assert_eq!(due(10, Some(30)), None);
        assert_eq!(due(5, Some(30)), Some(5));
        assert_eq!(due(1, Some(5)), None);
    }

    #[test]
    fn extreme_list_value_does_not_panic() {
        assert_eq!(
            due_reminder(&[u64::MAX], TimeDelta::minutes(5), None),
            None
        );
        assert!(reminder_window(u64::MAX).is_err());
    }

    #[tokio::test]
    async fn huge_reminder_setting_is_an_error_not_a_panic() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log).await);
        let config = testing::config().with_behavior(|behavior| {
            behavior.reminders = vec![u64::MAX];
        });
        let (db, path) = open("huge-reminder").await;
        db.bootstrap_owner(1).await.unwrap();

        assert!(send_due(&bot, &config, &db.scoped(1)).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Сохранённая прежней версией строка с окном, не помещающимся в календарь,
    /// загружается, её задача честно ошибается на checked-сложении, а соседний
    /// кабинет продолжает получать напоминания: чтение и тик не падают на
    /// старой строке.
    #[tokio::test]
    async fn legacy_oversize_row_does_not_stop_other_tutors() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("legacy-oversize-tick").await;
        testing::two_tutors(&db, 1, 2).await;
        // Окно сверх нового предела, которое действительно ломает checked-арифметику:
        // в TimeDelta такое число минут помещается, а прибавление к текущему времени
        // выходит за пределы DateTime. `MAX_REMINDER_MINUTES + 1` считалось бы штатно.
        let legacy = BehaviorSettings {
            reminders: vec![1_000_000_000_000],
            payment_reminders: vec![3],
            homework_reminders: vec![24],
            ..BehaviorSettings::test_default()
        };
        // Строка записана в обход нового предела: так её оставила прежняя версия.
        db.scoped(1).save_app_settings(&legacy.to_row()).await.unwrap();
        assert_eq!(
            configs
                .get(&db.scoped(1))
                .await
                .unwrap()
                .behavior()
                .reminders,
            legacy.reminders
        );

        let legacy_config = configs.get(&db.scoped(1)).await.unwrap();
        let err = send_due(&bot, &legacy_config, &db.scoped(1))
            .await
            .expect_err("окно из сохранённой строки должно ронять задачу кабинета");
        assert!(
            err.to_string().contains("выходит за допустимое время"),
            "ожидался отказ checked-сложения времени, а не другое: {err:#}"
        );

        // У обоих кабинетов есть урок в окне: без ошибки первый тоже отправил бы.
        let start = Utc::now().trunc_subsecs(0) + TimeDelta::minutes(20);
        let ivan = pupil(&db.scoped(1), 10, "Иван").await;
        lesson(&db.scoped(1), Who::Student(ivan.id), start.naive_utc()).await;
        let maria = pupil(&db.scoped(2), 20, "Мария").await;
        lesson(&db.scoped(2), Who::Student(maria.id), start.naive_utc()).await;

        // Тик общий: ошибка окна первого кабинета логируется, второй шлёт.
        tick(&bot, &configs, &db).await.unwrap();
        let sent = testing::sent(&log);
        assert_eq!(
            sent.iter().map(|(chat, _)| *chat).collect::<Vec<_>>(),
            vec![20, 2],
            "сломанный кабинет ничего не шлёт, соседний доставляет как обычно"
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missed_reminders_collapse_into_the_closest_one() {
        // Урок записан за 20 минут или бот лежал: только «за 30», без «за сутки».
        assert_eq!(due(20, None), Some(30));
        // Бот лежал с суточного напоминания до последних минут.
        assert_eq!(due(3, Some(1440)), Some(5));
    }

    fn dt(s: &str) -> DateTime<Utc> {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
            .unwrap()
            .and_utc()
    }

    #[test]
    fn texts() {
        let start = dt("2026-11-03 17:00:00");
        assert_eq!(
            when_notice(dt("2026-11-03 16:55:00"), start, chrono_tz::UTC).plain,
            "через 5 минут, в 17:00"
        );
        assert_eq!(
            when_notice(dt("2026-11-03 16:55:30"), start, chrono_tz::UTC).plain,
            "через 5 минут, в 17:00"
        );
        assert_eq!(
            when_notice(dt("2026-11-03 16:30:00"), start, chrono_tz::UTC).plain,
            "через 30 минут, в 17:00"
        );
        assert_eq!(
            when_notice(dt("2026-11-03 09:00:00"), start, chrono_tz::UTC).plain,
            "сегодня в 17:00"
        );
        assert_eq!(
            when_notice(dt("2026-11-02 17:00:00"), start, chrono_tz::UTC).plain,
            "завтра в 17:00"
        );
        assert_eq!(
            when_notice(dt("2026-10-31 17:00:00"), start, chrono_tz::UTC).plain,
            "вторник, 3.11 в 17:00"
        );
    }

    #[test]
    fn html_texts() {
        let start = dt("2026-11-03 17:00:00");

        // Ближайший час: «через N минут» — разница, её считает сервер; время — тег.
        let soon = when_notice(dt("2026-11-03 16:55:00"), start, chrono_tz::UTC);
        assert_eq!(soon.plain, "через 5 минут, в 17:00");
        assert_eq!(
            soon.html.as_deref(),
            Some("через 5 минут, в <tg-time unix=\"1793725200\" format=\"t\">17:00</tg-time>")
        );

        // Сегодня и завтра: весь момент — тег с днём недели и временем, fallback прежний.
        let today = when_notice(dt("2026-11-03 09:00:00"), start, chrono_tz::UTC);
        assert_eq!(today.plain, "сегодня в 17:00");
        assert_eq!(
            today.html.as_deref(),
            Some("<tg-time unix=\"1793725200\" format=\"wt\">сегодня в 17:00</tg-time>")
        );

        let tomorrow = when_notice(dt("2026-11-02 17:00:00"), start, chrono_tz::UTC);
        assert_eq!(tomorrow.plain, "завтра в 17:00");
        assert_eq!(
            tomorrow.html.as_deref(),
            Some("<tg-time unix=\"1793725200\" format=\"wt\">завтра в 17:00</tg-time>")
        );

        let far = when_notice(dt("2026-10-31 17:00:00"), start, chrono_tz::UTC);
        assert_eq!(far.plain, "вторник, 3.11 в 17:00");
        assert_eq!(
            far.html.as_deref(),
            Some("<tg-time unix=\"1793725200\" format=\"wt\">вторник, 3.11 в 17:00</tg-time>")
        );

        // Пояс получателя: в Москве (UTC+3) урок в 20:00, момент тот же — unix не меняется.
        let moscow = when_notice(dt("2026-11-03 16:55:00"), start, chrono_tz::Europe::Moscow);
        assert_eq!(moscow.plain, "через 5 минут, в 20:00");
        assert_eq!(
            moscow.html.as_deref(),
            Some("через 5 минут, в <tg-time unix=\"1793725200\" format=\"t\">20:00</tg-time>")
        );

        // Сообщение ученику целиком: префикс и материалы в обоих представлениях.
        let student = soon
            .clone()
            .prefix("Напоминание: урок ")
            .suffix("\nМатериалы к уроку ниже");
        assert_eq!(
            student.plain,
            "Напоминание: урок через 5 минут, в 17:00\nМатериалы к уроку ниже"
        );
        assert_eq!(
            student.html.as_deref(),
            Some(
                "Напоминание: урок через 5 минут, в \
                 <tg-time unix=\"1793725200\" format=\"t\">17:00</tg-time>\n\
                 Материалы к уроку ниже"
            )
        );

        // Репетитору — тот же текст, что и раньше, и без HTML.
        let tutor = tutor_notice("Математика", &soon, "");
        assert_eq!(tutor.html, None);
        assert_eq!(
            tutor.plain,
            "Напоминание: Математика, урок через 5 минут, в 17:00"
        );
    }

    /// Кнопки по рядам как пары (текст, callback data).
    fn buttons(keyboard: InlineKeyboardMarkup) -> Vec<Vec<(String, String)>> {
        keyboard
            .inline_keyboard
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|b| match b.kind {
                        InlineKeyboardButtonKind::CallbackData(data) => (b.text, data),
                        InlineKeyboardButtonKind::Url(url) => (b.text, url.to_string()),
                        _ => panic!("не callback-кнопка и не ссылка"),
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn reminder_buttons() {
        assert_eq!(
            buttons(student_keyboard(42, None, None)),
            vec![vec![("Не смогу прийти".to_string(), "nc:42".to_string())]]
        );
        assert_eq!(
            buttons(tutor_keyboard(42, None, None)),
            vec![vec![("Открыть урок".to_string(), "ls:42".to_string())]]
        );
    }

    #[test]
    fn stream_link_adds_a_url_button() {
        let join = vec![(
            "🎥 Подключиться".to_string(),
            "https://zoom.us/j/1".to_string(),
        )];
        let url = Some("https://zoom.us/j/1");
        let student = buttons(student_keyboard(42, url, None));
        assert_eq!(student.len(), 2);
        assert_eq!(student[1], join);
        let tutor = buttons(tutor_keyboard(42, url, None));
        assert_eq!(tutor.len(), 2);
        assert_eq!(tutor[1], join);
        // Испорченная ссылка не ломает напоминание.
        assert_eq!(buttons(student_keyboard(42, Some("мусор"), None)).len(), 1);
    }

    #[test]
    fn board_button_in_reminders() {
        let join = (
            "🎥 Подключиться".to_string(),
            "https://zoom.us/j/1".to_string(),
        );
        let desk = (
            "🖼 Доска".to_string(),
            "https://board.example/x".to_string(),
        );
        let stream = Some("https://zoom.us/j/1");
        let board = Some("https://board.example/x");
        // Обе ссылки: сначала трансляция, под ней доска.
        for keyboard in [
            student_keyboard(42, stream, board),
            tutor_keyboard(42, stream, board),
        ] {
            let rows = buttons(keyboard);
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[1], vec![join.clone()]);
            assert_eq!(rows[2], vec![desk.clone()]);
        }
        // Только доска: строка есть, строки трансляции нет.
        let rows = buttons(student_keyboard(42, None, board));
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1], vec![desk]);
        // Ни одной ссылки или испорченная доска: только кнопка действия.
        assert_eq!(buttons(student_keyboard(42, None, None)).len(), 1);
        assert_eq!(buttons(student_keyboard(42, None, Some("мусор"))).len(), 1);
    }

    /// Длинная ссылка на доску остаётся полной: в напоминании это кнопка, не текст.
    #[test]
    fn long_board_link_stays_full_in_reminders() {
        let url = format!("https://board.example/{}", "a".repeat(5000));
        for keyboard in [
            student_keyboard(42, None, Some(&url)),
            tutor_keyboard(42, None, Some(&url)),
        ] {
            let rows = buttons(keyboard);
            assert_eq!(rows[1], vec![("🖼 Доска".to_string(), url.clone())]);
        }
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-remind-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        (db, path)
    }

    async fn pupil(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User { id: user_id, username: None, name: name.to_string() })
            .await
            .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    /// Урок на час от `start`; пояс теста UTC, поэтому `and_utc` корректен.
    async fn lesson(db: &Db, who: Who, start: NaiveDateTime) -> i64 {
        let slot: UtcInterval =
            Interval::new(start.and_utc(), start.and_utc() + TimeDelta::hours(1));
        let Booking::Added(lessons) = db.add_lessons(who, &[slot]).await.unwrap() else {
            panic!("свободное время должно записаться");
        };
        lessons[0].id
    }

    #[tokio::test]
    async fn tick_uses_stored_tutor_timezone() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        // База — UTC и без напоминаний: сообщение с поясом Москвы может прийти
        // только из сохранённых настроек кабинета, а не из конфига `main`.
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("tick-tz").await;
        db.bootstrap_owner(1).await.unwrap();
        // Строка настроек как в бою: env задаёт все три списка, пустая колонка
        // списка не читается обратно (`BehaviorSettings::from_row` — ошибка).
        db.ensure_app_settings(
            &BehaviorSettings {
                reminders: vec![5, 30],
                payment_reminders: vec![1, 3],
                homework_reminders: vec![3, 24],
                timezone: chrono_tz::Europe::Moscow,
                ..BehaviorSettings::test_default()
            }
            .to_row(),
        )
        .await
        .unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let start = Utc::now().trunc_subsecs(0) + TimeDelta::minutes(10);
        lesson(&db, Who::Student(ivan.id), start.naive_utc()).await;

        tick(&bot, &configs, &db).await.unwrap();
        // Ученику и репетитору — по одному сообщению; репетитору — первое вступление.
        let sent = testing::sent(&log);
        assert_eq!(sent.iter().map(|(chat, _)| *chat).collect::<Vec<_>>(), vec![10, 1]);
        let tutor = &sent[1].1;
        assert!(tutor.contains("Напоминание: Иван, урок"));
        // Часы в поясе кабинета, а не базы: сравниваем именно часы, чтобы тест
        // не зависел от округления минут.
        let moscow = start.with_timezone(&chrono_tz::Europe::Moscow).naive_local();
        assert!(tutor.contains(&text::time(moscow)));
        assert!(!tutor.contains(&text::time(start.naive_utc())));

        // Повторный проход: напоминание уже отмечено, новых сообщений нет.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 2);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Отметка прежнего писателя без владельца не видна кабинету, но занимает
    /// глобальный ключ. Напоминание не уходит: локальная отметка не записана,
    /// поэтому каждый проход молчит, а не дублирует отправку.
    #[tokio::test]
    async fn mismatched_sent_mark_does_not_resend() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config().with_behavior(|b| b.reminders = vec![5, 30]);
        let (db, path) = open("mismatched-mark").await;
        db.bootstrap_owner(1).await.unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let start = Utc::now().trunc_subsecs(0) + TimeDelta::minutes(10);
        let id = lesson(&db, Who::Student(ivan.id), start.naive_utc()).await;
        db.exec_test_sql(&format!(
            "INSERT INTO reminders_sent (lesson_id, minutes_before) VALUES ({id}, 30)"
        ))
        .await
        .unwrap();

        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        assert!(testing::sent(&log).is_empty());
        // Повторный проход не шлёт и не трогает чужую строку.
        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        assert!(testing::sent(&log).is_empty());
        let upcoming = db
            .scoped(1)
            .upcoming_lessons(start - TimeDelta::hours(1), start + TimeDelta::hours(1))
            .await
            .unwrap();
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].sent_min, None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn two_tutors_get_their_own_reminders() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("two-tutors-reminders").await;
        testing::two_tutors(&db, 1, 2).await;
        let start = Utc::now().trunc_subsecs(0) + TimeDelta::minutes(10);
        let ivan = pupil(&db.scoped(1), 10, "Иван").await;
        let maria = pupil(&db.scoped(2), 20, "Мария").await;
        lesson(&db.scoped(1), Who::Student(ivan.id), start.naive_utc()).await;
        lesson(&db.scoped(2), Who::Student(maria.id), start.naive_utc()).await;

        tick(&bot, &configs, &db).await.unwrap();
        // Каждый кабинет шлёт своё: ученику, затем репетитору; кабинеты по id.
        let sent = testing::sent(&log);
        assert_eq!(
            sent.iter().map(|(chat, _)| *chat).collect::<Vec<_>>(),
            vec![10, 1, 20, 2]
        );
        assert!(sent[1].1.contains("Иван"));
        assert!(!sent[1].1.contains("Мария"));
        assert!(sent[3].1.contains("Мария"));
        assert!(!sent[3].1.contains("Иван"));

        // Повторный проход: оба напоминания уже отмечены своим кабинетом.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 4);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
