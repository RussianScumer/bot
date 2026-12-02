//! Домашнее задание к уроку и сдача работ учеником.
//!
//! Репетитор нажимает «📝 ДЗ» у урока, и всё, что он пришлёт боту до «Готово»,
//! становится заданием этого урока. Ученик получает задание по кнопке и сдаёт
//! работу: его сообщения с живым черновиком сдачи сохраняются как работы к уроку.
//! В отличие от материалов, ДЗ доступно и у прошедшего урока: блокирует только отмена.

use super::flow::Screen;
use super::keyboards::{button, none};
use super::lessons::{back_to_lesson, lesson_gone, lesson_screen};
use super::materials::material_of;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{DraftKind, LessonStatus, Student};
use crate::service::{Refusal, homework, lessons, now_utc};
use crate::text;
use anyhow::Result;
use teloxide::{prelude::*, types::InlineKeyboardMarkup};

/// Экран прикрепления задания: следующие сообщения репетитора пойдут к этому уроку.
pub async fn attach_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    notice: Option<&str>,
) -> Result<Screen> {
    let lesson = match homework::start_homework(config, db, lesson_id).await? {
        Ok(lesson) => lesson,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let count = db.homework_count(lesson_id).await?;

    let mut lines = Vec::new();
    if let Some(notice) = notice {
        lines.push(notice.to_string());
    }
    lines.push(format!(
        "📝 ДЗ к уроку: {}, {}",
        lesson.title,
        text::moment(config.local(lesson.starts_at))
    ));
    lines.push(
        "Пришлите текст или файлы: документы, фото, видео, аудио, голосовые. \
         Ученик получит задание сразу, ещё оно доступно по кнопке «📝 ДЗ»."
            .to_string(),
    );
    lines.push(format!("Прикреплено: {count}"));
    Ok(Screen::new(lines.join("\n"), keyboard(lesson_id, count)))
}

/// «Готово» репетитора: черновик заканчивается, ученики получают задание,
/// показывается карточка урока.
pub async fn done(bot: &Bot, config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    db.end_draft(config.id).await?;
    if db.homework_count(lesson_id).await? > 0 {
        // Недошедшее уведомление уже залогировано; результат доставки не показываем.
        homework::assign_notice(bot, config, db, lesson_id).await?;
    }
    lesson_screen(config, db, lesson_id).await
}

/// Удаляет задание неотменённого урока (прошедший — можно) вместе с файлами на диске,
/// снова экран прикрепления.
pub async fn clear(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let removed = match homework::clear_homework(config, db, lesson_id).await? {
        Ok(removed) => removed,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let notice = text::count(removed as usize, ["задание", "задания", "заданий"]);
    attach_screen(config, db, lesson_id, Some(&format!("Удалено: {notice}"))).await
}

/// Присылает задание урока репетитору или ученику урока (`student`).
/// Возвращает подсказку для нажавшего.
pub async fn show(
    bot: &Bot,
    config: &Config,
    db: &Db,
    user_id: i64,
    student: Option<&Student>,
    lesson_id: i64,
) -> Result<String> {
    Ok(
        match homework::send_homework(bot, config, db, user_id, student, lesson_id).await? {
            Ok(reply) => reply.message.to_string(),
            Err(refusal) => refusal.text(),
        },
    )
}

/// Присылает работы: репетитору все, ученику только его.
/// Возвращает подсказку для нажавшего.
pub async fn show_works(
    bot: &Bot,
    config: &Config,
    db: &Db,
    user_id: i64,
    student: Option<&Student>,
    lesson_id: i64,
) -> Result<String> {
    Ok(
        match homework::send_works(bot, config, db, user_id, student, lesson_id).await? {
            Ok(reply) => reply.message.to_string(),
            Err(refusal) => refusal.text(),
        },
    )
}

/// Меню ученика после просмотра задания: сдать работу и посмотреть свои.
pub async fn student_menu(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    // Чужой урок для ученика выглядит как несуществующий.
    if !db
        .lesson_recipients(lesson_id)
        .await?
        .contains(&student.user_id)
    {
        return Ok(lesson_gone());
    }
    if db.homework_count(lesson_id).await? == 0 {
        return Ok(Screen::new("Задания нет", none()));
    }
    let lines = [
        format!(
            "📝 ДЗ к уроку: {}, {}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        "Ваши уроки: /my".to_string(),
    ];
    let mut rows = Vec::new();
    if lesson.status != LessonStatus::Cancelled {
        rows.push(vec![button(
            "Сдать работу",
            Action::BeginSubmission { lesson_id },
        )]);
    }
    if db.student_work_count(lesson_id, student.id).await? > 0 {
        rows.push(vec![button("Домашнее задание", Action::ShowWorks { lesson_id })]);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// Экран сдачи: следующие сообщения ученика станут его работами к уроку.
pub async fn submit_screen(
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Screen> {
    let lesson = match homework::start_submission(config, db, student, lesson_id).await? {
        Ok(lesson) => lesson,
        // «К уроку» ученику не подходит: OpenLesson — кнопка репетитора.
        Err(refusal) => return Ok(Screen::new(refusal.text(), none())),
    };
    let count = db.student_work_count(lesson_id, student.id).await?;
    let lines = [
        format!(
            "📝 Сдача ДЗ к уроку: {}, {}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        "Пришлите файлы или текст работы: документы, фото, видео, аудио, голосовые. \
         Когда закончите, нажмите «Готово»."
            .to_string(),
        format!("Прикреплено: {count}"),
    ];
    Ok(Screen::new(lines.join("\n"), submit_keyboard(lesson_id)))
}

/// «Готово» ученика: черновик заканчивается, репетитор получает уведомление.
pub async fn submit_done(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<Screen> {
    Ok(
        match homework::finish_submission(bot, config, db, student, lesson_id).await? {
            Ok(reply) => Screen::new(reply.message, none()),
            Err(refusal) => Screen::new(refusal.text(), none()),
        },
    )
}

/// Сохраняет сообщение репетитора как задание урока из черновика.
/// Вызывается из `materials::attach`, пока жив черновик `Homework`.
pub(super) async fn attach(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    msg: &Message,
) -> Result<Option<Screen>> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(config.id).await?;
        return Ok(Some(lesson_gone()));
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        db.end_draft(config.id).await?;
        return Ok(Some(back_to_lesson(
            &format!("{reason}, задание не сохранено"),
            lesson_id,
        )));
    }
    let Some((kind, file_id, text)) = material_of(msg) else {
        return Ok(Some(Screen::new(
            "Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, \
             аудио или голосовое",
            keyboard(lesson_id, db.homework_count(lesson_id).await?),
        )));
    };
    let count = db
        .add_homework(lesson_id, kind, file_id, text, now_utc(config))
        .await?;
    // Пока репетитор присылает задание, черновик не истекает.
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Homework,
        lessons::draft_expires(config),
    )
    .await?;
    Ok(Some(Screen::new(
        format!(
            "📝 Добавлено к уроку {}, {}. Всего: {count}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        keyboard(lesson_id, count),
    )))
}

/// Сохраняет сообщение ученика как его работу к уроку из черновика сдачи.
/// `None` — черновика сдачи нет, отвечать не нужно.
pub(super) async fn attach_submission(
    config: &Config,
    db: &Db,
    student: &Student,
    msg: &Message,
) -> Result<Option<Screen>> {
    let Some((lesson_id, kind)) = db.draft(student.user_id, now_utc(config)).await? else {
        return Ok(None);
    };
    if kind != DraftKind::Submission {
        return Ok(None);
    }
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(student.user_id).await?;
        return Ok(Some(lesson_gone()));
    };
    if let Some(reason) = homework::homework_locked(config, &lesson) {
        db.end_draft(student.user_id).await?;
        return Ok(Some(Screen::new(
            format!("{reason}, работа не сохранена"),
            none(),
        )));
    }
    let Some((kind, file_id, text)) = material_of(msg) else {
        return Ok(Some(Screen::new(
            "Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, \
             аудио или голосовое",
            submit_keyboard(lesson_id),
        )));
    };
    let count = db
        .add_work(lesson_id, student.id, kind, file_id, text, now_utc(config))
        .await?;
    // Пока ученик присылает работы, черновик не истекает.
    db.start_draft(
        student.user_id,
        lesson_id,
        DraftKind::Submission,
        lessons::draft_expires(config),
    )
    .await?;
    Ok(Some(Screen::new(
        format!(
            "📥 Добавлено к уроку {}, {}. Всего: {count}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        submit_keyboard(lesson_id),
    )))
}

fn keyboard(lesson_id: i64, count: i64) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button("Готово", Action::HomeworkDone { lesson_id })]];
    if count > 0 {
        rows.push(vec![
            button("Показать", Action::ShowHomework { lesson_id }),
            button("Очистить", Action::ClearHomework { lesson_id }),
        ]);
    }
    InlineKeyboardMarkup::new(rows)
}

fn submit_keyboard(lesson_id: i64) -> InlineKeyboardMarkup {
    InlineKeyboardMarkup::new([vec![button("Готово", Action::SubmissionDone { lesson_id })]])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Booking;
    use crate::models::{MaterialKind, User, Who};
    use crate::schedule::Interval;
    use crate::service::booking;
    use crate::service::lessons::cancel;
    use crate::storage;
    use chrono::{NaiveDateTime, NaiveTime, TimeDelta};
    use teloxide::types::InlineKeyboardButtonKind;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-homework-screens-{name}-{}.db",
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

    /// Урок ученика: его id.
    async fn lesson_of(db: &Db, student: &Student, start: NaiveDateTime) -> i64 {
        booking::commit(
            &bot(),
            &config(),
            db,
            Who::Student(student.id),
            start,
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id
    }

    /// Текстовое сообщение ученика в личном чате.
    fn text_message(user_id: i64, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": user_id, "is_bot": false, "first_name": "Ученик"},
            "chat": {"id": user_id, "type": "private", "first_name": "Ученик"},
            "date": 0,
            "text": text,
        }))
        .unwrap()
    }

    /// Кнопки экрана как пары (текст, callback data).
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

    #[tokio::test]
    async fn attach_screen_starts_draft_and_allows_past() {
        let (db, path) = open("attach-screen").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        let screen = attach_screen(&config, &db, id, None).await.unwrap();
        assert!(screen.text.contains("Прикреплено: 0"));
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::Homework))
        );
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("hf:{id}"))]
        );

        // Прошедший урок разрешён: ДЗ делается после урока.
        let start = now_utc(&config) - TimeDelta::days(1);
        let past = Interval::new(start, start + TimeDelta::hours(1));
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let screen = attach_screen(&config, &db, lessons[0].id, None)
            .await
            .unwrap();
        assert!(screen.text.contains("Прикреплено: 0"));

        cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = attach_screen(&config, &db, id, None).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn submit_screen_checks_owner_and_status() {
        let (db, path) = open("submit-screen").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;

        let screen = submit_screen(&config, &db, &ivan, foreign).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        let screen = submit_screen(&config, &db, &ivan, own + 100).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");

        let screen = submit_screen(&config, &db, &ivan, own).await.unwrap();
        assert!(screen.text.contains("Прикреплено: 0"));
        assert_eq!(
            db.draft(ivan.user_id, now_utc(&config)).await.unwrap(),
            Some((own, DraftKind::Submission))
        );
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("hd:{own}"))]
        );

        cancel(&bot(), &config, &db, own, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = submit_screen(&config, &db, &ivan, own).await.unwrap();
        assert_eq!(screen.text, "Урок отменён");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attach_submission_saves_work_and_extends_draft() {
        let (db, path) = open("attach-submission").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let msg = text_message(ivan.user_id, "Решение");

        // Без черновика сообщение не перехватывается.
        assert!(
            attach_submission(&config, &db, &ivan, &msg)
                .await
                .unwrap()
                .is_none()
        );

        // Черновик почти истёк: прикрепление продлевает его на полчаса.
        db.start_draft(
            ivan.user_id,
            id,
            DraftKind::Submission,
            now_utc(&config) + TimeDelta::seconds(1),
        )
        .await
        .unwrap();
        let screen = attach_submission(&config, &db, &ivan, &msg)
            .await
            .unwrap()
            .unwrap();
        assert!(screen.text.contains("Всего: 1"));
        assert_eq!(db.student_work_count(id, ivan.id).await.unwrap(), 1);
        assert_eq!(
            db.draft(ivan.user_id, now_utc(&config) + TimeDelta::minutes(10))
                .await
                .unwrap(),
            Some((id, DraftKind::Submission))
        );
        assert_eq!(
            buttons(&screen),
            [("Готово".to_string(), format!("hd:{id}"))]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_menu_offers_submission_and_works() {
        let (db, path) = open("student-menu").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert_eq!(screen.text, "Задания нет");
        assert!(buttons(&screen).is_empty());

        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert!(screen.text.contains("Ваши уроки: /my"));
        assert_eq!(
            buttons(&screen),
            [("Сдать работу".to_string(), format!("hb:{id}"))]
        );

        db.add_work(
            id,
            ivan.id,
            MaterialKind::Text,
            None,
            Some("Решение"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = student_menu(&config, &db, &ivan, id).await.unwrap();
        assert_eq!(
            buttons(&screen),
            [
                ("Сдать работу".to_string(), format!("hb:{id}")),
                ("Домашнее задание".to_string(), format!("hr:{id}")),
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_menu_hides_foreign_lesson() {
        let (db, path) = open("student-menu-foreign").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let other = student(&db, 2, "Пётр").await;
        let foreign = lesson_of(&db, &other, tomorrow(13)).await;
        db.add_homework(
            foreign,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();

        // Чужой урок выглядит как несуществующий: ни названия, ни кнопок.
        let screen = student_menu(&config, &db, &ivan, foreign).await.unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert!(buttons(&screen).is_empty());

        // Свой урок по-прежнему показывает меню.
        let own = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            own,
            MaterialKind::Text,
            None,
            Some("Читать гл. 2"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = student_menu(&config, &db, &ivan, own).await.unwrap();
        assert!(screen.text.contains("Ваши уроки: /my"));
        assert_eq!(
            buttons(&screen),
            [("Сдать работу".to_string(), format!("hb:{own}"))]
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn clear_removes_disk_files() {
        let (db, path) = open("bot-clear").await;
        let mut config = config();
        config.uploads_dir =
            std::env::temp_dir().join(format!("bot-test-bot-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // По файлу на диске у материалов и у задания.
        let material = storage::save(&config.uploads_dir, b"data").await.unwrap();
        let homework_file = storage::save(&config.uploads_dir, b"data").await.unwrap();
        db.add_material_file(
            id,
            MaterialKind::Document,
            "материал.pdf",
            "application/pdf",
            material.size as i64,
            &material.name,
            None,
            now_utc(&config),
        )
        .await
        .unwrap();
        db.add_homework_file(
            id,
            MaterialKind::Document,
            "задание.pdf",
            "application/pdf",
            homework_file.size as i64,
            &homework_file.name,
            None,
            now_utc(&config),
        )
        .await
        .unwrap();

        let screen = crate::bot::materials::clear(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Удалено: 1 материал"));
        let screen = clear(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Удалено: 1 задание"));

        // Файлы удалены с диска, счётчики обнулены.
        assert!(!storage::path(&config.uploads_dir, &material.name).exists());
        assert!(!storage::path(&config.uploads_dir, &homework_file.name).exists());
        assert_eq!(db.material_count(id).await.unwrap(), 0);
        assert_eq!(db.homework_count(id).await.unwrap(), 0);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }
}
