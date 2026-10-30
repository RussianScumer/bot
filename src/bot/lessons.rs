//! Расписание: неделя и сегодняшние уроки репетитора, карточка урока с отменой и уроки ученика в `/my`.
//! Перенос урока — в `reschedule`.
//!
//! Как и в `flow`, каждый экран — функция, возвращающая `Screen`, а всё состояние
//! лежит в `callback_data`. Урок каждый раз перечитывается из базы: кнопка могла
//! пролежать долго, и урок за это время могли отменить или он мог пройти.

use super::flow::Screen;
use super::groups;
use super::keyboards::{button, none};
use super::stream;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{LessonDetails, LessonStatus, Student};
use crate::schedule::week_start;
use crate::{notify, text};
use anyhow::Result;
use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeDelta, Utc};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Сколько ближайших уроков показывать ученику в `/my` с кнопками.
const MY_LESSONS: usize = 10;

/// Уроки недели, начинающейся с `monday`, по дням, и навигация по неделям.
pub async fn week_screen(config: &Config, db: &Db, monday: NaiveDate) -> Result<Screen> {
    let next = monday + TimeDelta::weeks(1);
    let from = monday.and_time(NaiveTime::MIN);
    let to = next.and_time(NaiveTime::MIN);
    // Границы местные, а база в UTC: берём с запасом в день с каждой стороны,
    // как в `flow::local_busy`, и отсекаем лишнее по местной дате.
    let lessons: Vec<_> = db
        .lessons_between(
            from.and_utc() - TimeDelta::days(1),
            to.and_utc() + TimeDelta::days(1),
        )
        .await?
        .into_iter()
        .filter(|l| (monday..next).contains(&config.local(l.starts_at).date()))
        .collect();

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
            rows.push(vec![button(
                format!(
                    "{} {} {}",
                    text::day_button(start.date()),
                    text::time(start),
                    lesson.title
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
        rows.push(vec![button(
            format!("{} {}", text::time(start), lesson.title),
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

    if let Some(group_id) = lesson.group_id {
        let names = groups::member_names(db, group_id).await?;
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
        }
        None => {
            rows.push(vec![button(
                "📎 Материалы",
                Action::AttachMaterials { lesson_id },
            )]);
            rows.push(vec![button("Перенести", Action::MoveLesson { lesson_id })]);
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
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    if let Some(reason) = locked(config, &lesson) {
        return Ok(back_to_lesson(reason, lesson_id));
    }
    // Серия отменяется с выбранного урока: прошедшие уроки уже были, их не трогаем.
    // У разового урока серии нет, и `whole_series` (его мог подделать клиент) не важен.
    let starts = match lesson.series_id {
        Some(series_id) if whole_series => db.cancel_series(series_id, lesson.starts_at).await?,
        _ if db.cancel_lesson(lesson.id).await? => vec![lesson.starts_at],
        _ => Vec::new(),
    };
    if starts.is_empty() {
        // Урок успели отменить между проверкой и запросом.
        return Ok(back_to_lesson("Урок уже отменён", lesson_id));
    }

    let starts: Vec<_> = starts.into_iter().map(|at| config.local(at)).collect();
    let summary = text::lessons_summary(&starts, &[]);
    let (done, notice) = match starts.len() {
        1 => ("Урок отменён", format!("Урок отменён: {summary}")),
        _ => ("Уроки отменены", format!("Уроки отменены: {summary}")),
    };
    let mut done = format!("{done}. {}: {summary}", lesson.title);
    let recipients = db.lesson_recipients(lesson.id).await?;
    if !notify::send_all(bot, &recipients, &notice).await {
        done.push_str("\nУченику сообщение не доставлено");
    }
    let keyboard = InlineKeyboardMarkup::new([vec![to_week(config, &lesson)]]);
    Ok(Screen::new(done, keyboard))
}

/// Будущие уроки ученика, под каждым кнопка «не смогу прийти», а если к уроку
/// есть материалы, то и «материалы».
pub async fn my_screen(config: &Config, db: &Db, student: &Student) -> Result<Screen> {
    let lessons = db.student_lessons_from(student.id, now_utc(config)).await?;
    if lessons.is_empty() {
        return Ok(Screen::new("Ближайших уроков нет", none()));
    }
    let mut lines = vec!["Ваши уроки:".to_string()];
    let mut rows = Vec::new();
    // Ссылки показанных уроков без повторов: у серии урока одна ссылка.
    let mut links: Vec<(&str, &str)> = Vec::new();
    for lesson in lessons.iter().take(MY_LESSONS) {
        if let Some(url) = lesson.stream_url.as_deref()
            && !links.iter().any(|(known, _)| *known == url)
        {
            links.push((url, lesson.title.as_str()));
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
) -> Result<&'static str> {
    // Чужой урок для ученика выглядит так же, как несуществующий.
    if !db
        .lesson_recipients(lesson_id)
        .await?
        .contains(&student.user_id)
    {
        return Ok("Урок не найден");
    }
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok("Урок не найден");
    };
    if locked(config, &lesson).is_some() {
        return Ok("Этот урок уже прошёл или отменён");
    }
    let moment = text::moment(config.local(lesson.starts_at));
    let text = if lesson.group_id.is_some() {
        format!(
            "{} ({}) не сможет прийти: {moment}",
            student.name, lesson.title
        )
    } else {
        format!("{} не сможет прийти: {moment}", student.name)
    };
    let keyboard = InlineKeyboardMarkup::new([vec![button(
        "Открыть урок",
        Action::OpenLesson { lesson_id },
    )]]);
    Ok(if notify::send_with(bot, config.id, text, keyboard).await {
        "Репетитор получил сообщение"
    } else {
        "Не удалось передать сообщение, напишите репетитору сами"
    })
}

/// Почему урок нельзя отменить или перенести; `None` — можно.
pub(super) fn locked(config: &Config, lesson: &LessonDetails) -> Option<&'static str> {
    if lesson.status == LessonStatus::Cancelled {
        Some("Урок отменён")
    } else if lesson.starts_at <= now_utc(config) {
        Some("Урок уже прошёл")
    } else {
        None
    }
}

pub(super) fn now_utc(config: &Config) -> DateTime<Utc> {
    config.now().with_timezone(&Utc)
}

/// «К неделе»: неделя, в которую попадает урок.
pub(super) fn to_week(config: &Config, lesson: &LessonDetails) -> InlineKeyboardButton {
    let monday = week_start(config.local(lesson.starts_at).date());
    button("« К неделе", Action::Week { monday })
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
    use teloxide::types::InlineKeyboardButtonKind;

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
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
}
