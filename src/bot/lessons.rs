//! Расписание: неделя и сегодняшние уроки репетитора, карточка урока с отменой и уроки ученика в `/my`.
//! Перенос урока — в `reschedule`.
//!
//! Как и в `flow`, каждый экран — функция, возвращающая `Screen`, а всё состояние
//! лежит в `callback_data`. Урок каждый раз перечитывается из базы: кнопка могла
//! пролежать долго, и урок за это время могли отменить или он мог пройти.

use super::flow::Screen;
use super::keyboards::{button, none};
use super::stream;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{Attendance, LessonDetails, LessonStatus, Student};
use crate::schedule::week_start;
use crate::service::{self, Refusal, locked, now_utc};
use crate::text;
use anyhow::Result;
use chrono::{Datelike, NaiveDate, TimeDelta};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Сколько ближайших уроков показывать ученику в `/my` с кнопками.
const MY_LESSONS: usize = 10;

/// Уроки недели, начинающейся с `monday`, по дням, и навигация по неделям.
pub async fn week_screen(config: &Config, db: &Db, monday: NaiveDate) -> Result<Screen> {
    let next = monday + TimeDelta::weeks(1);
    let lessons = service::week_lessons(config, db, monday).await?;

    let mut lines = vec![format!(
        "Неделя {} – {}",
        text::date(monday),
        text::date(next - TimeDelta::days(1))
    )];
    if lessons.is_empty() {
        lines.push("Уроков нет".to_string());
    }
    let mut rows = Vec::new();
    // chunk_by склеивает только соседей, поэтому база отдаёт уроки по порядку.
    let day = |l: &LessonDetails| config.local(l.starts_at).date();
    for lessons in lessons.chunk_by(|a, b| day(a) == day(b)) {
        lines.push(String::new());
        lines.push(text::day_button(day(&lessons[0])));
        for lesson in lessons {
            let start = config.local(lesson.starts_at);
            let series = if lesson.series_id.is_some() {
                " ↻"
            } else {
                ""
            };
            lines.push(format!("{} {}{series}", text::time(start), lesson.title));
            let paid = service::payments::lesson_status(config, db, lesson).await?;
            rows.push(vec![button(
                format!(
                    "{} {} {} · {}",
                    text::day_button(start.date()),
                    text::time(start),
                    lesson.title,
                    paid.label()
                ),
                Action::OpenLesson {
                    lesson_id: lesson.id,
                },
            )]);
        }
    }
    rows.extend(week_nav(monday, week_start(config.now().date_naive())));
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// Навигация под неделей: соседние недели, затем «Сегодня» (если показана
/// не текущая неделя) и «➕ Записать».
fn week_nav(monday: NaiveDate, current: NaiveDate) -> Vec<Vec<InlineKeyboardButton>> {
    let mut actions = Vec::new();
    if monday != current {
        actions.push(button("Сегодня", Action::Week { monday: current }));
    }
    actions.push(button("➕ Записать", Action::AddLesson));
    vec![
        vec![
            button(
                "« Пред. неделя",
                Action::Week {
                    monday: monday - TimeDelta::weeks(1),
                },
            ),
            button(
                "След. неделя »",
                Action::Week {
                    monday: monday + TimeDelta::weeks(1),
                },
            ),
        ],
        actions,
    ]
}

/// Уроки репетитора, оставшиеся на сегодня: идущий сейчас и ещё не начавшиеся.
pub async fn today_screen(config: &Config, db: &Db) -> Result<Screen> {
    let now = now_utc(config);
    let today = config.local(now).date();
    // Идущий урок начался раньше `now`, поэтому берём с запасом и отсекаем
    // по местной дате и концу урока, как в `week_screen`.
    let lessons: Vec<_> = db
        .lessons_between(now - TimeDelta::days(1), now + TimeDelta::days(1))
        .await?
        .into_iter()
        .filter(|l| config.local(l.starts_at).date() == today && l.ends_at > now)
        .collect();
    if lessons.is_empty() {
        return Ok(Screen::new("На сегодня уроков больше нет", none()));
    }

    let mut lines = vec![format!("Сегодня, {}:", text::day_button(today))];
    let mut rows = Vec::new();
    for lesson in &lessons {
        let start = config.local(lesson.starts_at);
        lines.push(format!("{} {}", text::time(start), lesson.title));
        let paid = service::payments::lesson_status(config, db, lesson).await?;
        rows.push(vec![button(
            format!("{} {} · {}", text::time(start), lesson.title, paid.label()),
            Action::OpenLesson {
                lesson_id: lesson.id,
            },
        )]);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// Карточка урока: кто (у группы и участники), когда, серия или разовый, и что с ним можно сделать.
pub async fn lesson_screen(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    let start = config.local(lesson.starts_at);
    let mut lines = vec![
        lesson.title.clone(),
        format!(
            "{}–{}",
            text::moment(start),
            text::time(config.local(lesson.ends_at))
        ),
        match lesson.series_id {
            Some(_) => "Повторяется каждую неделю".to_string(),
            None => "Разовый урок".to_string(),
        },
    ];

    // Оплата: покрытие будущего урока или журнал прошлого, у группы — по активным участникам.
    let paid = service::payments::lesson_status(config, db, &lesson).await?;
    lines.push(paid.label().to_string());

    if let Some(group_id) = lesson.group_id {
        let names = service::member_names(db, group_id).await?;
        lines.push(match names.is_empty() {
            true => "Участников пока нет".to_string(),
            false => format!("Участники: {}", names.join(", ")),
        });
    }

    if let Some(url) = &lesson.stream_url {
        lines.push(format!("🔗 {url}"));
    }

    let materials = db.material_count(lesson.id).await?;
    if materials > 0 {
        lines.push(format!("📎 Материалов: {materials}"));
    }
    let homework = db.homework_count(lesson.id).await?;
    if homework > 0 {
        lines.push(format!("📝 Задание: {homework}"));
    }
    // Срок и сдача ДЗ: только у неотменённого урока с заданием.
    let due_status = if homework > 0 && lesson.status != LessonStatus::Cancelled {
        service::homework::status(config, db, lesson.id).await?
    } else {
        None
    };
    if let Some(status) = &due_status {
        lines.push(match status.due {
            Some(due) => format!("⏰ Срок: {}", text::moment(due)),
            None => "⏰ Срок: не задан".to_string(),
        });
        lines.push(format!("Сдали: {} из {}", status.submitted, status.total));
        for pupil in &status.students {
            lines.push(match pupil.submitted_at {
                Some(at) if pupil.late => {
                    format!("✅ {} — {} (поздно)", pupil.name, text::time(at))
                }
                Some(at) => format!("✅ {} — {}", pupil.name, text::time(at)),
                None => format!("❌ {}", pupil.name),
            });
        }
    }
    let works = db.work_count(lesson.id).await?;
    if works > 0 {
        lines.push(format!("📥 Работы: {works}"));
    }
    if let Some(mark) = lesson.attendance {
        lines.push(match mark {
            Attendance::Attended => "✅ Был".to_string(),
            Attendance::Absent => "❌ Пропустил".to_string(),
        });
    }

    let mut rows = Vec::new();
    let lesson_id = lesson.id;
    match locked(config, &lesson) {
        Some(reason) => {
            lines.push(reason.to_string());
            if materials > 0 {
                rows.push(vec![button(
                    "📎 Показать материалы",
                    Action::ShowMaterials { lesson_id },
                )]);
            }
            // ДЗ доступно и у прошедшего урока, но не у отменённого.
            if lesson.status != LessonStatus::Cancelled {
                rows.push(vec![
                    button("📝 ДЗ", Action::AttachHomework { lesson_id }),
                    button("📋 ДЗ на доске", Action::AttachBoardHomework { lesson_id }),
                ]);
                if let Some(status) = &due_status {
                    rows.push(due_row(lesson_id, status.due.is_some()));
                }
            }
            if works > 0 {
                rows.push(vec![button(
                    "Показать работы",
                    Action::ShowWorks { lesson_id },
                )]);
            }
            // Отметка посещаемости — только у прошедшего активного урока.
            if lesson.status == LessonStatus::Active && lesson.ends_at <= now_utc(config) {
                rows.push(attendance_buttons(lesson_id, lesson.attendance));
            }
        }
        None => {
            rows.push(vec![button(
                "📎 Материалы",
                Action::AttachMaterials { lesson_id },
            )]);
            rows.push(vec![
                button("📝 ДЗ", Action::AttachHomework { lesson_id }),
                button("📋 ДЗ на доске", Action::AttachBoardHomework { lesson_id }),
            ]);
            if let Some(status) = &due_status {
                rows.push(due_row(lesson_id, status.due.is_some()));
            }
            if works > 0 {
                rows.push(vec![button(
                    "Показать работы",
                    Action::ShowWorks { lesson_id },
                )]);
            }
            rows.push(vec![button("Перенести", Action::MoveLesson { lesson_id })]);
            rows.push(vec![button(
                "Длительность",
                Action::LessonDuration { lesson_id },
            )]);
            rows.push(vec![button(
                "Отменить урок",
                Action::AskCancel {
                    lesson_id,
                    whole_series: false,
                },
            )]);
            if lesson.series_id.is_some() {
                rows.push(vec![button(
                    "Отменить серию",
                    Action::AskCancel {
                        lesson_id,
                        whole_series: true,
                    },
                )]);
            }
        }
    }
    // Вне `locked` намеренно: состав относится к будущим урокам группы, что бы ни было с этим.
    if let Some(group_id) = lesson.group_id {
        rows.push(vec![button("👥 Состав", Action::GroupMembers { group_id })]);
    }
    // Ссылка принадлежит ученику или группе, поэтому тоже вне `locked`.
    rows.push(vec![button(
        "🔗 Ссылка на трансляцию",
        Action::StreamLink { lesson_id },
    )]);
    // Ссылка на доску тоже принадлежит ученику или группе, поэтому вне `locked`.
    rows.push(vec![button("🖼 Доска", Action::BoardLink { lesson_id })]);
    // В тексте карточки ссылки нет: её длина не должна упираться в лимит Telegram.
    // Полный адрес открывается кнопкой и только у своего ученика или группы.
    if lesson.board_url.is_some()
        && let Some(who) = stream::who_of(&lesson)
        && let Some(url) = db.board_url(who).await?
        && let Some(button) = stream::join_button(&url, "🖼 Открыть доску")
    {
        rows.push(vec![button]);
    }
    rows.push(vec![to_week(config, &lesson)]);
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// «Точно отменить?»: промахнуться пальцем по кнопке в метро легко.
pub async fn ask_cancel_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(back_to_lesson(reason, lesson_id));
    }
    let start = config.local(lesson.starts_at);
    let question = if whole_series && lesson.series_id.is_some() {
        format!(
            "Отменить серию? {}: {} в {}, все уроки начиная с {}",
            lesson.title,
            text::every_weekday(start.date().weekday()),
            text::time(start),
            text::date(start.date())
        )
    } else {
        format!("Отменить урок? {}, {}", lesson.title, text::moment(start))
    };
    let keyboard = InlineKeyboardMarkup::new([
        vec![button(
            "Да, отменить",
            Action::CancelLesson {
                lesson_id,
                whole_series,
            },
        )],
        vec![button("Нет", Action::OpenLesson { lesson_id })],
    ]);
    Ok(Screen::new(question, keyboard))
}

/// Отменяет урок или все следующие уроки серии и уведомляет учеников урока.
pub async fn cancel(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
) -> Result<Screen> {
    Ok(
        match service::lessons::cancel(bot, config, db, lesson_id, whole_series).await? {
            Ok(cancelled) => Screen::new(
                cancelled.done_text(),
                InlineKeyboardMarkup::new([vec![to_week(config, &cancelled.lesson)]]),
            ),
            Err(Refusal::NotFound(_)) => lesson_gone(),
            Err(refusal) => back_to_lesson(&refusal.text(), lesson_id),
        },
    )
}

/// Отметка посещаемости от репетитора: сервис перепроверяет урок, карточка перерисовывается.
pub async fn set_attendance(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    mark: Option<Attendance>,
) -> Result<Screen> {
    Ok(
        match service::lessons::set_attendance(bot, config, db, lesson_id, mark).await? {
            Ok(()) => lesson_screen(config, db, lesson_id).await?,
            Err(Refusal::NotFound(_)) => lesson_gone(),
            Err(refusal) => back_to_lesson(&refusal.text(), lesson_id),
        },
    )
}

/// Будущие уроки ученика, под каждым кнопка «не смогу прийти», а если к уроку
/// есть материалы или ДЗ, то и кнопки их просмотра.
pub async fn my_screen(config: &Config, db: &Db, student: &Student) -> Result<Screen> {
    let lessons = db.student_lessons_from(student.id, now_utc(config)).await?;
    if lessons.is_empty() {
        return Ok(Screen::new("Ближайших уроков нет", none()));
    }
    let mut lines = vec!["Ваши уроки:".to_string()];
    let mut rows = Vec::new();
    // Ссылки показанных уроков без повторов: у серии урока одна ссылка.
    let mut links: Vec<(&str, &str)> = Vec::new();
    let mut boards: Vec<(&str, &str)> = Vec::new();
    for lesson in lessons.iter().take(MY_LESSONS) {
        if let Some(url) = lesson.stream_url.as_deref()
            && !links.iter().any(|(known, _)| *known == url)
        {
            links.push((url, lesson.title.as_str()));
        }
        if let Some(url) = lesson.board_url.as_deref()
            && !boards.iter().any(|(known, _)| *known == url)
        {
            boards.push((url, lesson.title.as_str()));
        }
        let start = config.local(lesson.starts_at);
        lines.push(if lesson.group_id.is_some() {
            format!("{} {}", text::moment(start), lesson.title)
        } else {
            text::moment(start)
        });
        let lesson_id = lesson.id;
        let day = format!("{} {}", text::day_button(start.date()), text::time(start));
        let mut row = vec![button(
            format!("Не смогу: {day}"),
            Action::CantCome { lesson_id },
        )];
        if db.material_count(lesson_id).await? > 0 {
            row.push(button(
                format!("📎 {day}"),
                Action::ShowMaterials { lesson_id },
            ));
        }
        if db.homework_count(lesson_id).await? > 0 {
            row.push(button(
                format!("📝 {day}"),
                Action::ShowHomework { lesson_id },
            ));
        }
        rows.push(row);
    }
    let single = links.len() == 1;
    for (url, title) in links {
        let label = if single {
            "🎥 Подключиться".to_string()
        } else {
            format!("🎥 {title}")
        };
        rows.extend(stream::join_button(url, label).map(|b| vec![b]));
    }
    let single_board = boards.len() == 1;
    for (url, title) in boards {
        let label = if single_board {
            "🖼 Доска".to_string()
        } else {
            format!("🖼 {title}")
        };
        rows.extend(stream::join_button(url, label).map(|b| vec![b]));
    }
    if lessons.len() > MY_LESSONS {
        lines.push(format!("и ещё {}", lessons.len() - MY_LESSONS));
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// «Не смогу прийти» от ученика: репетитор получает сообщение с кнопкой карточки
/// урока, а отменять или переносить решает сам. Возвращает ответ ученику.
pub async fn cant_come(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    lesson_id: i64,
) -> Result<String> {
    Ok(
        match service::lessons::cant_come(bot, config, db, student, lesson_id).await? {
            Ok(reply) => reply.message.to_string(),
            Err(refusal) => refusal.text(),
        },
    )
}

/// «К неделе»: неделя, в которую попадает урок.
pub(super) fn to_week(config: &Config, lesson: &LessonDetails) -> InlineKeyboardButton {
    let monday = week_start(config.local(lesson.starts_at).date());
    button("« К неделе", Action::Week { monday })
}

/// Ряд отметок посещаемости: без отметки — «был»/«пропустил», с отметкой —
/// противоположная и «снять».
fn attendance_buttons(lesson_id: i64, mark: Option<Attendance>) -> Vec<InlineKeyboardButton> {
    let set = |m: Option<Attendance>| {
        button(
            match m {
                Some(Attendance::Attended) => "✅ Был",
                Some(Attendance::Absent) => "❌ Пропустил",
                None => "✖ Снять",
            },
            Action::SetAttendance { lesson_id, mark: m },
        )
    };
    match mark {
        None => vec![
            set(Some(Attendance::Attended)),
            set(Some(Attendance::Absent)),
        ],
        Some(Attendance::Attended) => vec![set(Some(Attendance::Absent)), set(None)],
        Some(Attendance::Absent) => vec![set(Some(Attendance::Attended)), set(None)],
    }
}

/// Ряд срока ДЗ: «⏰ Срок» всегда, «Убрать срок» — только когда срок задан.
fn due_row(lesson_id: i64, has_due: bool) -> Vec<InlineKeyboardButton> {
    let mut row = vec![button("⏰ Срок", Action::HomeworkDue { lesson_id })];
    if has_due {
        row.push(button("Убрать срок", Action::ClearHomeworkDue { lesson_id }));
    }
    row
}

pub(super) fn back_to_lesson(text: &str, lesson_id: i64) -> Screen {
    let keyboard =
        InlineKeyboardMarkup::new([vec![button("« К уроку", Action::OpenLesson { lesson_id })]]);
    Screen::new(text, keyboard)
}

pub(super) fn lesson_gone() -> Screen {
    Screen::new("Урок не найден", none())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::{Booking, PaymentPatch};
    use crate::models::{MaterialKind, User, Who};
    use crate::schedule::Interval;
    use chrono::NaiveDateTime;
    use teloxide::types::InlineKeyboardButtonKind;
    use std::sync::RwLock;

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-lessons-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            behavior: RwLock::new(BehaviorSettings::test_default()),
            id: 1,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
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
        service::booking::commit(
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

    /// Прошедший урок ученика: кончился час назад.
    async fn past_lesson(db: &Db, student: &Student) -> i64 {
        let start = now_utc(&config()) - TimeDelta::hours(2);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(student.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        lessons[0].id
    }

    /// Счёт ученика на 4 занятия; `paid` сразу отмечает оплату. Возвращает id счёта.
    async fn invoice(db: &Db, student_id: i64, paid: bool) -> i64 {
        let p = db
            .add_payment(
                student_id,
                None,
                None,
                4,
                6000,
                day("2026-12-15"),
                now_utc(&config()),
            )
            .await
            .unwrap();
        if paid {
            mark_paid(db, p.id).await;
        }
        p.id
    }

    /// Отметить счёт оплаченным, как это делает репетитор.
    async fn mark_paid(db: &Db, payment_id: i64) {
        db.update_payment(
            payment_id,
            &PaymentPatch {
                paid: Some(true),
                ..Default::default()
            },
            now_utc(&config()),
        )
        .await
        .unwrap();
    }

    /// Кнопки по рядам как пары (текст, callback data).
    fn rows(rows: Vec<Vec<InlineKeyboardButton>>) -> Vec<Vec<(String, String)>> {
        rows.into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|b| match b.kind {
                        InlineKeyboardButtonKind::CallbackData(data) => (b.text, data),
                        other => panic!("не callback-кнопка: {other:?}"),
                    })
                    .collect()
            })
            .collect()
    }

    /// Callback-кнопки экрана как пары: `rows` на URL-кнопках паникует.
    fn callback_pairs(rows: Vec<Vec<InlineKeyboardButton>>) -> Vec<(String, String)> {
        rows.into_iter()
            .flatten()
            .filter_map(|b| match b.kind {
                InlineKeyboardButtonKind::CallbackData(data) => Some((b.text, data)),
                _ => None,
            })
            .collect()
    }

    /// URL-кнопки экрана как пары (текст, адрес): `rows` на них паникует.
    fn url_buttons(rows: Vec<Vec<InlineKeyboardButton>>) -> Vec<(String, String)> {
        rows.into_iter()
            .flatten()
            .filter_map(|b| match b.kind {
                InlineKeyboardButtonKind::Url(url) => Some((b.text, url.to_string())),
                _ => None,
            })
            .collect()
    }

    fn pairs(raw: &[&[(&str, &str)]]) -> Vec<Vec<(String, String)>> {
        raw.iter()
            .map(|row| {
                row.iter()
                    .map(|(t, d)| (t.to_string(), d.to_string()))
                    .collect()
            })
            .collect()
    }

    #[test]
    fn week_nav_today_only_off_current_week() {
        let current = day("2026-11-02");
        assert_eq!(
            rows(week_nav(current, current)),
            pairs(&[
                &[
                    ("« Пред. неделя", "wk:20261026"),
                    ("След. неделя »", "wk:20261109")
                ],
                &[("➕ Записать", "ad")],
            ])
        );
        assert_eq!(
            rows(week_nav(day("2026-11-16"), current)),
            pairs(&[
                &[
                    ("« Пред. неделя", "wk:20261109"),
                    ("След. неделя »", "wk:20261123")
                ],
                &[("Сегодня", "wk:20261102"), ("➕ Записать", "ad")],
            ])
        );
    }

    #[tokio::test]
    async fn lesson_card_shows_homework_and_works() {
        let (db, path) = open("card").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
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

        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("📝 Задание: 1"));
        assert!(screen.text.contains("📥 Работы: 1"));
        let buttons = rows(screen.keyboard.inline_keyboard);
        assert!(buttons.contains(&vec![
            ("📝 ДЗ".to_string(), format!("hw:{id}")),
            ("📋 ДЗ на доске".to_string(), format!("bw:{id}")),
        ]));
        assert!(buttons.contains(&vec![("Показать работы".to_string(), format!("hr:{id}"))]));

        // У прошедшего урока ДЗ есть: оно делается после урока.
        let start = now_utc(&config) - TimeDelta::days(1);
        let past = Interval::new(start, start + TimeDelta::hours(1));
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let past_id = lessons[0].id;
        let screen = lesson_screen(&config, &db, past_id).await.unwrap();
        assert!(
            rows(screen.keyboard.inline_keyboard).contains(&vec![
                ("📝 ДЗ".to_string(), format!("hw:{past_id}")),
                ("📋 ДЗ на доске".to_string(), format!("bw:{past_id}")),
            ])
        );

        // У отменённого ДЗ нет, а просмотр работ остаётся.
        service::lessons::cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        let buttons = rows(screen.keyboard.inline_keyboard);
        assert!(
            !buttons
                .iter()
                .flatten()
                .any(|(text, _)| text == "📝 ДЗ" || text == "📋 ДЗ на доске")
        );
        assert!(buttons.contains(&vec![("Показать работы".to_string(), format!("hr:{id}"))]));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_card_shows_due_and_submissions() {
        let (db, path) = open("card-due").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();

        // Без срока: «не задан», никто не сдал, «Убрать срок» нет.
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("⏰ Срок: не задан"));
        assert!(screen.text.contains("Сдали: 0 из 1"));
        assert!(screen.text.contains("❌ Иван"));
        let buttons = rows(screen.keyboard.inline_keyboard);
        assert!(buttons.contains(&vec![("⏰ Срок".to_string(), format!("hu:{id}"))]));
        assert!(!buttons.iter().flatten().any(|(text, _)| text == "Убрать срок"));

        // Срок задан: строка срока и «Убрать срок» в том же ряду.
        db.set_homework_due(id, Some(tomorrow(18).and_utc()))
            .await
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(
            screen
                .text
                .contains(&format!("⏰ Срок: {}", text::moment(tomorrow(18))))
        );
        let buttons = rows(screen.keyboard.inline_keyboard);
        assert!(buttons.contains(&vec![
            ("⏰ Срок".to_string(), format!("hu:{id}")),
            ("Убрать срок".to_string(), format!("ux:{id}")),
        ]));

        // Сдача: счётчик и ✅ со временем.
        db.mark_submitted(id, ivan.id, now_utc(&config))
            .await
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Сдали: 1 из 1"));
        assert!(screen.text.contains(&format!(
            "✅ Иван — {}",
            text::time(config.local(now_utc(&config)))
        )));

        // Срок в прошлом (база не проверяет): сдача считается поздней.
        db.set_homework_due(id, Some(now_utc(&config) - TimeDelta::hours(2)))
            .await
            .unwrap();
        db.mark_submitted(id, ivan.id, now_utc(&config))
            .await
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains(&format!(
            "✅ Иван — {} (поздно)",
            text::time(config.local(now_utc(&config)))
        )));

        // Прошедший урок: кнопка срока остаётся (ДЗ делается после урока).
        let past = past_lesson(&db, &ivan).await;
        db.add_homework(
            past,
            MaterialKind::Text,
            None,
            Some("Читать гл. 2"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = lesson_screen(&config, &db, past).await.unwrap();
        assert!(
            rows(screen.keyboard.inline_keyboard)
                .contains(&vec![("⏰ Срок".to_string(), format!("hu:{past}"))])
        );

        // Без задания: ни строк срока, ни кнопки.
        let plain = lesson_of(&db, &ivan, tomorrow(12)).await;
        let screen = lesson_screen(&config, &db, plain).await.unwrap();
        assert!(!screen.text.contains("⏰ Срок"));
        assert!(!screen.text.contains("Сдали:"));
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(text, _)| text == "⏰ Срок")
        );

        // Отменённый урок: ни строк срока, ни кнопки.
        service::lessons::cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(!screen.text.contains("⏰ Срок:"));
        assert!(!screen.text.contains("Сдали:"));
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(text, _)| text == "⏰ Срок")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_card_group_submissions() {
        let (db, path) = open("card-group-due").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let start = tomorrow(14).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Group(python.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;
        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();

        // Никто не сдал: оба ❌.
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Сдали: 0 из 2"));
        assert!(screen.text.contains("❌ Иван"));
        assert!(screen.text.contains("❌ Мария"));

        // Иван сдал: счётчик, ✅ у Ивана, ❌ у Марии; порядок по имени.
        db.mark_submitted(id, ivan.id, now_utc(&config))
            .await
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("Сдали: 1 из 2"));
        assert!(screen.text.contains(&format!(
            "✅ Иван — {}",
            text::time(config.local(now_utc(&config)))
        )));
        assert!(screen.text.contains("❌ Мария"));
        assert!(screen.text.find("✅ Иван").unwrap() < screen.text.find("❌ Мария").unwrap());
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_card_attendance_buttons() {
        let (db, path) = open("attendance-card").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = past_lesson(&db, &ivan).await;

        // Без отметки: обе кнопки, строки отметки в тексте нет.
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(!screen.text.contains("✅ Был"));
        assert!(!screen.text.contains("❌ Пропустил"));
        assert!(rows(screen.keyboard.inline_keyboard).contains(&vec![
            ("✅ Был".to_string(), format!("at:{id}:attended")),
            ("❌ Пропустил".to_string(), format!("at:{id}:absent")),
        ]));

        // Отметка «был»: противоположная + снять, строка в тексте.
        db.set_attendance(id, Some(Attendance::Attended))
            .await
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("✅ Был"));
        assert!(rows(screen.keyboard.inline_keyboard).contains(&vec![
            ("❌ Пропустил".to_string(), format!("at:{id}:absent")),
            ("✖ Снять".to_string(), format!("at:{id}:")),
        ]));

        // Отметка «пропустил».
        db.set_attendance(id, Some(Attendance::Absent))
            .await
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(screen.text.contains("❌ Пропустил"));
        assert!(rows(screen.keyboard.inline_keyboard).contains(&vec![
            ("✅ Был".to_string(), format!("at:{id}:attended")),
            ("✖ Снять".to_string(), format!("at:{id}:")),
        ]));

        // Снятие: снова обе кнопки.
        db.set_attendance(id, None).await.unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(rows(screen.keyboard.inline_keyboard).contains(&vec![
            ("✅ Был".to_string(), format!("at:{id}:attended")),
            ("❌ Пропустил".to_string(), format!("at:{id}:absent")),
        ]));

        // Будущий урок: кнопок отметки нет.
        let future = lesson_of(&db, &ivan, tomorrow(11)).await;
        let screen = lesson_screen(&config, &db, future).await.unwrap();
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(_, data)| data.starts_with("at:"))
        );

        // Идущий сейчас урок: кнопок отметки нет.
        let start = now_utc(&config) - TimeDelta::minutes(30);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let ongoing = lessons[0].id;
        let screen = lesson_screen(&config, &db, ongoing).await.unwrap();
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(_, data)| data.starts_with("at:"))
        );

        // Отменённый урок: кнопок отметки нет.
        service::lessons::cancel(&bot(), &config, &db, future, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = lesson_screen(&config, &db, future).await.unwrap();
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(_, data)| data.starts_with("at:"))
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn my_screen_offers_homework() {
        let (db, path) = open("my").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Без задания кнопки ДЗ нет.
        let screen = my_screen(&config, &db, &ivan).await.unwrap();
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(_, data)| data == &format!("ho:{id}"))
        );

        db.add_homework(
            id,
            MaterialKind::Text,
            None,
            Some("Читать гл. 1"),
            now_utc(&config),
        )
        .await
        .unwrap();
        let screen = my_screen(&config, &db, &ivan).await.unwrap();
        let start = config.local(db.lesson(id).await.unwrap().unwrap().starts_at);
        let day = format!("{} {}", text::day_button(start.date()), text::time(start));
        assert!(
            rows(screen.keyboard.inline_keyboard)
                .iter()
                .any(|row| { row.contains(&(format!("📝 {day}"), format!("ho:{id}"))) })
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_link_on_card_and_my() {
        let (db, path) = open("board-link").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let first = lesson_of(&db, &ivan, tomorrow(11)).await;
        let second = lesson_of(&db, &ivan, tomorrow(13)).await;

        // Без ссылки на карточке нет строки со ссылкой, но кнопка «🖼 Доска» есть:
        // через неё ссылку и задают, как у трансляции.
        let screen = lesson_screen(&config, &db, first).await.unwrap();
        assert!(!screen.text.lines().any(|line| line.starts_with("🖼 ")));
        assert!(
            rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(text, data)| text == "🖼 Доска" && data == &format!("bl:{first}"))
        );

        // Ссылка ученика: в тексте карточки её нет, есть кнопка «🖼 Доска»
        // и одна ссылка в /my на два урока.
        let url = "https://board.example/ivan";
        assert!(
            db.set_board_url(Who::Student(ivan.id), Some(url))
                .await
                .unwrap()
        );
        let screen = lesson_screen(&config, &db, first).await.unwrap();
        assert!(!screen.text.lines().any(|line| line.starts_with("🖼 ")));
        assert!(!screen.text.contains(url));
        assert!(
            callback_pairs(screen.keyboard.inline_keyboard.clone())
                .contains(&("🖼 Доска".to_string(), format!("bl:{first}")))
        );
        assert!(
            url_buttons(screen.keyboard.inline_keyboard)
                .contains(&("🖼 Открыть доску".to_string(), url.to_string()))
        );
        let screen = my_screen(&config, &db, &ivan).await.unwrap();
        assert_eq!(
            url_buttons(screen.keyboard.inline_keyboard),
            [("🖼 Доска".to_string(), url.to_string())]
        );

        // У группового урока своя ссылка: в /my две кнопки с названиями уроков,
        // общая ссылка ученика не повторяется.
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        let start = tomorrow(15).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Group(python.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert!(lessons[0].id > second);
        let group_url = "https://board.example/python";
        assert!(
            db.set_board_url(Who::Group(python.id), Some(group_url))
                .await
                .unwrap()
        );
        let screen = my_screen(&config, &db, &ivan).await.unwrap();
        assert_eq!(
            url_buttons(screen.keyboard.inline_keyboard),
            [
                ("🖼 Иван".to_string(), url.to_string()),
                ("🖼 👥 Python".to_string(), group_url.to_string()),
            ]
        );
        let _ = std::fs::remove_file(&path);
    }

    /// Длинная ссылка на доску вообще не попадает в текст карточки: он остаётся
    /// коротким, а полный адрес открывается кнопкой и есть в /my.
    #[tokio::test]
    async fn long_board_url_keeps_card_short_and_button_full() {
        let (db, path) = open("board-long").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let first = lesson_of(&db, &ivan, tomorrow(11)).await;
        let url = format!("https://board.example/{}", "a".repeat(5000));
        assert!(
            db.set_board_url(Who::Student(ivan.id), Some(&url))
                .await
                .unwrap()
        );

        let screen = lesson_screen(&config, &db, first).await.unwrap();
        assert!(screen.text.chars().count() < 4096);
        assert!(!screen.text.lines().any(|line| line.starts_with("🖼 ")));
        assert!(!screen.text.contains(&url));
        assert!(
            url_buttons(screen.keyboard.inline_keyboard)
                .contains(&("🖼 Открыть доску".to_string(), url.clone()))
        );

        let screen = my_screen(&config, &db, &ivan).await.unwrap();
        assert!(!screen.text.contains(&url));
        assert_eq!(
            url_buttons(screen.keyboard.inline_keyboard),
            [("🖼 Доска".to_string(), url.clone())]
        );
        // Сохранённый адрес не обрезан.
        assert_eq!(
            db.board_url(Who::Student(ivan.id)).await.unwrap(),
            Some(url)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn week_screen_shows_payment_labels() {
        let (db, path) = open("week-paid").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let petr = student(&db, 3, "Пётр").await;
        let inv_ivan = invoice(&db, ivan.id, false).await;
        invoice(&db, maria.id, true).await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let ivan_id = lesson_of(&db, &ivan, tomorrow(10)).await;
        let maria_id = lesson_of(&db, &maria, tomorrow(11)).await;
        let petr_id = lesson_of(&db, &petr, tomorrow(12)).await;
        let start = tomorrow(13).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Group(python.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let group_lesson = lessons[0].id;

        let monday = week_start(tomorrow(10).date());
        let screen = week_screen(&config, &db, monday).await.unwrap();
        let stamp = |h: u32| {
            let t = tomorrow(h);
            format!("{} {}", text::day_button(t.date()), text::time(t))
        };
        let ivan_text = format!("{} Иван · Не оплачено", stamp(10));
        let maria_text = format!("{} Мария · Оплачено занятие", stamp(11));
        let petr_text = format!("{} Пётр · Не выставлены счета", stamp(12));
        // В группе смешанное состояние: у Ивана счёт не оплачен.
        let group_text = format!("{} 👥 Python · Не оплачено", stamp(13));
        let ivan_data = format!("ls:{ivan_id}");
        let maria_data = format!("ls:{maria_id}");
        let petr_data = format!("ls:{petr_id}");
        let group_data = format!("ls:{group_lesson}");
        let buttons = rows(screen.keyboard.inline_keyboard);
        assert_eq!(
            buttons[..4],
            pairs(&[
                &[(ivan_text.as_str(), ivan_data.as_str())],
                &[(maria_text.as_str(), maria_data.as_str())],
                &[(petr_text.as_str(), petr_data.as_str())],
                &[(group_text.as_str(), group_data.as_str())],
            ])
        );
        // Подписи только на кнопках: строки расписания не меняются.
        let ivan_line = format!("{} Иван", text::time(tomorrow(10)));
        assert!(screen.text.contains(&ivan_line));
        assert!(!screen.text.contains("Оплачено занятие"));
        assert!(!screen.text.contains("Не оплачено"));
        assert!(!screen.text.contains("Не выставлены счета"));

        // Иван оплачивает: его урок и группа (все активные участники оплачены).
        mark_paid(&db, inv_ivan).await;
        let screen = week_screen(&config, &db, monday).await.unwrap();
        let buttons = rows(screen.keyboard.inline_keyboard);
        assert!(buttons.contains(&vec![(
            format!("{} Иван · Оплачено занятие", stamp(10)),
            format!("ls:{ivan_id}"),
        )]));
        assert!(buttons.contains(&vec![(
            format!("{} 👥 Python · Оплачено занятие", stamp(13)),
            format!("ls:{group_lesson}"),
        )]));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn today_screen_shows_payment_labels() {
        let (db, path) = open("today-paid").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        // Идущий сейчас урок: кончится через полчаса.
        let start = now_utc(&config) - TimeDelta::minutes(30);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;
        let time = text::time(config.local(start));
        let data = format!("ls:{id}");

        // Счетов нет.
        let screen = today_screen(&config, &db).await.unwrap();
        let text = format!("{time} Иван · Не выставлены счета");
        assert_eq!(
            rows(screen.keyboard.inline_keyboard),
            pairs(&[&[(text.as_str(), data.as_str())]])
        );
        assert!(screen.text.contains(&format!("{time} Иван")));
        assert!(!screen.text.contains("Не выставлены счета"));

        // Счёт выставлен, но не оплачен.
        let inv = invoice(&db, ivan.id, false).await;
        let screen = today_screen(&config, &db).await.unwrap();
        let text = format!("{time} Иван · Не оплачено");
        assert_eq!(
            rows(screen.keyboard.inline_keyboard),
            pairs(&[&[(text.as_str(), data.as_str())]])
        );

        // Оплата.
        mark_paid(&db, inv).await;
        let screen = today_screen(&config, &db).await.unwrap();
        let text = format!("{time} Иван · Оплачено занятие");
        assert_eq!(
            rows(screen.keyboard.inline_keyboard),
            pairs(&[&[(text.as_str(), data.as_str())]])
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_card_shows_payment_label() {
        let (db, path) = open("card-paid").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        // Строка 0 — название, 1 — время, 2 — серия, 3 — подпись оплаты.
        let line3 = |screen: &Screen| screen.text.lines().nth(3).unwrap().to_string();

        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(screen.text.lines().nth(2).unwrap(), "Разовый урок");
        assert_eq!(line3(&screen), "Не выставлены счета");

        let inv = invoice(&db, ivan.id, false).await;
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(line3(&screen), "Не оплачено");

        mark_paid(&db, inv).await;
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(line3(&screen), "Оплачено занятие");

        // Серия: подпись сразу после строки «Повторяется каждую неделю».
        let s = tomorrow(15).and_utc();
        let Booking::Added(series) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[
                    Interval::new(s, s + TimeDelta::hours(1)),
                    Interval::new(
                        s + TimeDelta::days(1),
                        s + TimeDelta::days(1) + TimeDelta::hours(1),
                    ),
                ],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let screen = lesson_screen(&config, &db, series[0].id).await.unwrap();
        assert_eq!(
            screen.text.lines().nth(2).unwrap(),
            "Повторяется каждую неделю"
        );
        assert_eq!(line3(&screen), "Оплачено занятие");

        // Прошедший урок без строки журнала — не списано, код `unpaid`.
        let past = past_lesson(&db, &ivan).await;
        let screen = lesson_screen(&config, &db, past).await.unwrap();
        assert_eq!(line3(&screen), "Не оплачено");

        // Отменённый урок: подпись на месте, причина блокировки — в конце.
        service::lessons::cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(line3(&screen), "Оплачено занятие");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_card_group_payment_label() {
        let (db, path) = open("card-group-paid").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let maria = student(&db, 2, "Мария").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let start = tomorrow(14).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Group(python.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;

        // Ни у кого нет счетов; подпись перед строкой участников.
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(screen.text.lines().nth(2).unwrap(), "Разовый урок");
        assert_eq!(screen.text.lines().nth(3).unwrap(), "Не выставлены счета");
        assert_eq!(
            screen.text.lines().nth(4).unwrap(),
            "Участники: Иван, Мария"
        );

        // Оплачен только Иван: смешанное состояние — не оплачено.
        invoice(&db, ivan.id, true).await;
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(screen.text.lines().nth(3).unwrap(), "Не оплачено");

        // Все активные участники оплачены.
        invoice(&db, maria.id, true).await;
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(screen.text.lines().nth(3).unwrap(), "Оплачено занятие");

        // Неактивная Мария не учитывается: оплачено, участников один.
        db.deactivate_student(maria.user_id).await.unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert_eq!(screen.text.lines().nth(3).unwrap(), "Оплачено занятие");
        assert_eq!(screen.text.lines().nth(4).unwrap(), "Участники: Иван");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_card_offers_duration_only_unlocked() {
        let (db, path) = open("card-duration").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        // Кнопка стоит сразу после «Перенести».
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        let buttons = rows(screen.keyboard.inline_keyboard);
        let move_row = buttons
            .iter()
            .position(|row| row == &vec![("Перенести".to_string(), format!("mo:{id}"))])
            .unwrap();
        assert_eq!(
            buttons[move_row + 1],
            vec![("Длительность".to_string(), format!("du:{id}"))]
        );

        // У прошедшего и отменённого урока кнопки нет.
        let past = past_lesson(&db, &ivan).await;
        let screen = lesson_screen(&config, &db, past).await.unwrap();
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(_, data)| data.starts_with("du:"))
        );
        service::lessons::cancel(&bot(), &config, &db, id, false)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let screen = lesson_screen(&config, &db, id).await.unwrap();
        assert!(
            !rows(screen.keyboard.inline_keyboard)
                .iter()
                .flatten()
                .any(|(_, data)| data.starts_with("du:"))
        );
        let _ = std::fs::remove_file(&path);
    }
}
