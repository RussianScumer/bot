//! Длительность урока: ввод минут сообщением → подтверждение → сохранение.
//! Как и в `reschedule`, всё состояние лежит в `callback_data`, а урок каждый раз
//! перечитывается из базы. Область правки — один урок или вся серия — выбирается
//! на экране подтверждения: черновик хранит только урок.
//!
//! Проверки и запись — в `service::duration`.

use super::flow::Screen;
use super::keyboards::{button, menu};
use super::lessons::{back_to_lesson, lesson_gone};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::DraftKind;
use crate::service::lessons::draft_expires;
use crate::service::{BAD_MINUTES, Refusal, duration, locked, moving};
use crate::text;
use anyhow::Result;
use teloxide::{prelude::*, types::InlineKeyboardMarkup};

/// Экран ввода: следующее сообщение репетитора станет длительностью урока в минутах.
pub async fn input_screen(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(back_to_lesson(reason, lesson_id));
    }
    db.start_draft(config.id, lesson_id, DraftKind::Duration, draft_expires(config))
        .await?;
    let start = config.local(lesson.starts_at);
    Ok(Screen::new(
        format!(
            "{}, {}–{}. Пришлите длительность в минутах, например 90",
            lesson.title,
            text::moment(start),
            text::time(config.local(lesson.ends_at))
        ),
        InlineKeyboardMarkup::new([vec![button("Готово", Action::MaterialsDone { lesson_id })]]),
    ))
}

/// Сообщение репетитора при черновике длительности: целое число минут больше нуля.
/// Плохое сообщение черновик не стирает: число можно прислать следующим.
pub async fn save_minutes(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    msg: &Message,
) -> Result<Screen> {
    let again =
        || InlineKeyboardMarkup::new([vec![button("Готово", Action::MaterialsDone { lesson_id })]]);
    let minutes = msg
        .text()
        .and_then(|t| t.trim().parse::<u64>().ok())
        .filter(|m| *m > 0);
    let Some(minutes) = minutes else {
        return Ok(Screen::new(BAD_MINUTES, again()));
    };
    db.end_draft(config.id).await?;
    confirm_screen(config, db, lesson_id, minutes).await
}

/// Подтверждение: что получится и куда сохранить — в один урок или во всю серию.
pub async fn confirm_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    minutes: u64,
) -> Result<Screen> {
    let prepared = match duration::prepare(config, db, lesson_id, false, minutes).await? {
        Ok(prepared) => prepared,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let mut lines = vec![format!(
        "{}: {}. Сохранить?",
        prepared.target.lesson.title, prepared.summary
    )];
    let mut buttons = vec![button(
        "Сохранить",
        Action::SaveDuration {
            lesson_id,
            minutes,
            whole_series: false,
        },
    )];
    // Кнопка серии — только когда есть следующие уроки. Занятое время серии не
    // прячет кнопку: commit перепроверит всё при нажатии и откажет текстом.
    if let Ok(series) = moving::target(config, db, lesson_id, true).await? {
        if series.whole_series && series.lessons.len() > 1 {
            lines.push(format!("Все следующие уроки серии станут по {minutes} мин"));
            buttons.push(button(
                "Сохранить для серии",
                Action::SaveDuration {
                    lesson_id,
                    minutes,
                    whole_series: true,
                },
            ));
        }
    }
    Ok(Screen::new(
        lines.join("\n"),
        menu(buttons, 1, Some(Action::OpenLesson { lesson_id })),
    ))
}

/// Сохраняет длительность и показывает итог. Всё проверяется заново: кнопка могла
/// пролежать долго, а её данные мог подделать клиент.
pub async fn save(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    minutes: u64,
    whole_series: bool,
) -> Result<Screen> {
    Ok(
        match duration::commit(bot, config, db, lesson_id, whole_series, minutes).await? {
            Ok(changed) => Screen::new(
                changed.done_text(),
                InlineKeyboardMarkup::new([vec![button(
                    "К уроку",
                    Action::OpenLesson { lesson_id },
                )]]),
            ),
            Err(Refusal::NotFound(_)) => lesson_gone(),
            Err(refusal) => back_to_lesson(&refusal.text(), lesson_id),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Booking;
    use crate::models::{Student, User, Who};
    use crate::schedule::Interval;
    use crate::service::{booking, now_utc};
    use chrono::{NaiveDateTime, NaiveTime, TimeDelta};
    use teloxide::types::InlineKeyboardButtonKind;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-duration-screens-{name}-{}.db",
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

    /// Уроки владельца; id созданных уроков по порядку.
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

    /// Текстовое сообщение репетитора в личном чате.
    fn text_message(text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": 1, "is_bot": false, "first_name": "Репетитор"},
            "chat": {"id": 1, "type": "private", "first_name": "Репетитор"},
            "date": 0,
            "text": text,
        }))
        .unwrap()
    }

    /// Фото без подписи: не текст, длительность из него не читается.
    fn photo_message() -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": 1, "is_bot": false, "first_name": "Репетитор"},
            "chat": {"id": 1, "type": "private", "first_name": "Репетитор"},
            "date": 0,
            "photo": [{"file_id": "F", "file_unique_id": "U", "width": 10, "height": 10}],
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn input_screen_starts_draft_and_checks_lesson() {
        let (db, path) = open("input").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];

        let screen = input_screen(&config, &db, id).await.unwrap();
        assert_eq!(
            screen.text,
            format!(
                "Иван, {}–11:00. Пришлите длительность в минутах, например 90",
                text::moment(tomorrow(10))
            )
        );
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Duration))
        );
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("mf:{id}"))]
        );

        // Отменённый урок: отказ с возвратом к уроку.
        let cancelled = book(&db, Who::Student(ivan.id), tomorrow(12), 1).await[0];
        db.cancel_lesson(cancelled).await.unwrap();
        let screen = input_screen(&config, &db, cancelled).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{cancelled}"))]
        );

        // Прошедший урок заперт так же: locked() смотрит на начало.
        let start = now_utc(&config) - TimeDelta::hours(2);
        let Booking::Added(past) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let screen = input_screen(&config, &db, past[0].id).await.unwrap();
        assert_eq!(screen.text, "Урок уже прошёл");

        // Несуществующий урок.
        let screen = input_screen(&config, &db, id + 100).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bad_minutes_reprompt_and_keep_draft() {
        let (db, path) = open("bad").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        input_screen(&config, &db, id).await.unwrap();

        for text in ["abc", "0", "-5", "1.5", "90 мин", ""] {
            let screen = save_minutes(&config, &db, id, &text_message(text))
                .await
                .unwrap();
            assert_eq!(screen.text, BAD_MINUTES, "{text:?}");
            assert_eq!(
                buttons(&screen),
                [("Готово".to_string(), format!("mf:{id}"))],
                "{text:?}"
            );
            assert_eq!(
                db.draft(config.id, now_utc(&config)).await.unwrap(),
                Some((id, DraftKind::Duration)),
                "{text:?}"
            );
        }
        // Фото без подписи — тоже не число, черновик остаётся.
        let screen = save_minutes(&config, &db, id, &photo_message()).await.unwrap();
        assert_eq!(screen.text, BAD_MINUTES);
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Duration))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn valid_minutes_end_draft_and_show_confirm() {
        let (db, path) = open("confirm").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        input_screen(&config, &db, id).await.unwrap();

        // Пробелы по краям не мешают; черновик стёрт.
        let screen = save_minutes(&config, &db, id, &text_message(" 90 "))
            .await
            .unwrap();
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);
        assert_eq!(
            screen.text,
            format!(
                "Иван: {}–11:30, было до 11:00. Сохранить?",
                text::moment(tomorrow(10))
            )
        );
        assert_eq!(
            buttons(&screen),
            [
                ("Сохранить".to_string(), format!("ds:{id}:90:0")),
                ("« Назад".to_string(), format!("ls:{id}")),
                ("Выйти".to_string(), "x".to_string()),
            ]
        );

        // Число, не помещающееся в TimeDelta: черновик уже стёрт, отказ с возвратом.
        input_screen(&config, &db, id).await.unwrap();
        let screen = save_minutes(&config, &db, id, &text_message("18446744073709551615"))
            .await
            .unwrap();
        assert_eq!(screen.text, BAD_MINUTES);
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);

        // Урок отменили, пока репетитор набирал число: черновик стёрт, отказ.
        input_screen(&config, &db, id).await.unwrap();
        db.cancel_lesson(id).await.unwrap();
        let screen = save_minutes(&config, &db, id, &text_message("90"))
            .await
            .unwrap();
        assert_eq!(screen.text, "Урок отменён");
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn series_button_needs_more_than_one_future_lesson() {
        let (db, path) = open("series").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let ids = book(&db, Who::Student(ivan.id), tomorrow(10), 2).await;
        input_screen(&config, &db, ids[0]).await.unwrap();

        let screen = save_minutes(&config, &db, ids[0], &text_message("90"))
            .await
            .unwrap();
        // Первая строка — итог одного урока; серия лишь предлагается второй кнопкой.
        assert_eq!(
            screen.text.lines().next().unwrap(),
            format!(
                "Иван: {}–11:30, было до 11:00. Сохранить?",
                text::moment(tomorrow(10))
            )
        );
        assert!(screen.text.contains("Все следующие уроки серии станут по 90 мин"));
        assert!(buttons(&screen).contains(&(
            "Сохранить для серии".to_string(),
            format!("ds:{}:90:1", ids[0])
        )));

        // У последнего урока серии следующих нет: кнопки серии нет.
        input_screen(&config, &db, ids[1]).await.unwrap();
        let screen = save_minutes(&config, &db, ids[1], &text_message("90"))
            .await
            .unwrap();
        assert!(
            !buttons(&screen)
                .iter()
                .any(|(text, _)| text == "Сохранить для серии")
        );
        assert!(!screen.text.contains("станут по"));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn save_changes_ends_and_reports() {
        let (db, path) = open("save").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];

        let screen = save(&bot(), &config, &db, id, 90, false).await.unwrap();
        let lesson = db.lesson(id).await.unwrap().unwrap();
        assert_eq!(lesson.starts_at, tomorrow(10).and_utc());
        assert_eq!(
            lesson.ends_at,
            tomorrow(10).and_utc() + TimeDelta::minutes(90)
        );
        assert_eq!(
            screen.text,
            format!(
                "Длительность изменена. Иван: {}–11:30, было до 11:00\nУченику сообщение не доставлено",
                text::moment(tomorrow(10))
            )
        );
        assert_eq!(
            buttons(&screen),
            [("К уроку".to_string(), format!("ls:{id}"))]
        );

        // Повторное нажатие той же кнопки: длительность уже такая.
        let again = save(&bot(), &config, &db, id, 90, false).await.unwrap();
        assert_eq!(again.text, "Урок уже такой длительности");

        // Серия: концы всех следующих уроков меняются, начала и серия остаются.
        let ids = book(&db, Who::Student(ivan.id), tomorrow(12), 3).await;
        let screen = save(&bot(), &config, &db, ids[0], 90, true).await.unwrap();
        assert_eq!(
            screen.text,
            "Длительность изменена. Иван: 3 урока, теперь по 90 мин\nУченику сообщение не доставлено"
        );
        for id in ids {
            let lesson = db.lesson(id).await.unwrap().unwrap();
            assert_eq!(lesson.ends_at, lesson.starts_at + TimeDelta::minutes(90));
            assert!(lesson.series_id.is_some());
        }
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn save_refuses_missing_locked_and_taken() {
        let (db, path) = open("refuse").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let petr = student(&db, 2, "Пётр").await;
        let id = book(&db, Who::Student(ivan.id), tomorrow(10), 1).await[0];
        book(&db, Who::Student(petr.id), tomorrow(11), 1).await;

        // Соседний урок занимает время: расширение отказывает целиком.
        let screen = save(&bot(), &config, &db, id, 90, false).await.unwrap();
        assert_eq!(screen.text, "Это время занято другим уроком");
        assert_eq!(
            buttons(&screen),
            [("« К уроку".to_string(), format!("ls:{id}"))]
        );
        assert_eq!(
            db.lesson(id).await.unwrap().unwrap().ends_at,
            tomorrow(11).and_utc()
        );

        // Отменённый и несуществующий уроки.
        db.cancel_lesson(id).await.unwrap();
        let screen = save(&bot(), &config, &db, id, 90, false).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        let screen = save(&bot(), &config, &db, id + 100, 90, false).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());
        let _ = std::fs::remove_file(&path);
    }
}