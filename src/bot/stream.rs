//! Ссылка на трансляцию: одна на ученика или группу, а не на урок.
//!
//! Репетитор нажимает «🔗 Ссылка на трансляцию» у урока, и его следующее сообщение
//! сохраняется как ссылка ученика или группы этого урока. Как и у материалов, режим
//! «следующее сообщение» лежит в базе (`material_drafts`, вид `link`). Ссылку показывают
//! напоминания, `/my` и карточка урока.

use super::flow::Screen;
use super::keyboards::button;
use super::lessons::{back_to_lesson, lesson_gone, lesson_screen};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{DraftKind, LessonDetails, Who};
use crate::service::lessons::draft_expires;
use anyhow::Result;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};
use url::Url;

/// Чья ссылка: ученика или группы урока.
fn who_of(lesson: &LessonDetails) -> Option<Who> {
    match (lesson.student_id, lesson.group_id) {
        (Some(id), _) => Some(Who::Student(id)),
        (None, Some(id)) => Some(Who::Group(id)),
        (None, None) => None,
    }
}

/// Экран ссылки: следующее сообщение репетитора станет ссылкой.
/// Урок не проверяется на `locked`: ссылка принадлежит ученику или группе, а не уроку.
pub async fn link_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    notice: Option<&str>,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    let Some(who) = who_of(&lesson) else {
        return Ok(lesson_gone());
    };
    db.start_draft(config.id, lesson_id, DraftKind::Link, draft_expires(config))
        .await?;
    let current = db.stream_url(who).await?;

    let mut lines = Vec::new();
    if let Some(notice) = notice {
        lines.push(notice.to_string());
    }
    lines.push(format!("🔗 Ссылка на трансляцию: {}", lesson.title));
    lines.push(current.clone().unwrap_or_else(|| "не задана".to_string()));
    lines.push(
        "Пришлите ссылку, например https://… Она будет в каждом напоминании и в /my у ученика"
            .to_string(),
    );
    let mut rows = vec![vec![button("Готово", Action::MaterialsDone { lesson_id })]];
    if current.is_some() {
        rows.push(vec![button(
            "Удалить ссылку",
            Action::ClearStreamLink { lesson_id },
        )]);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// «Удалить ссылку».
pub async fn clear(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    let Some(who) = who_of(&lesson) else {
        return Ok(lesson_gone());
    };
    db.set_stream_url(who, None).await?;
    link_screen(config, db, lesson_id, Some("Ссылка удалена")).await
}

/// Сообщение репетитора при черновике-ссылке: сохраняет его как ссылку.
/// Если это не ссылка, черновик остаётся.
pub async fn save(config: &Config, db: &Db, lesson_id: i64, msg: &Message) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(config.id).await?;
        return Ok(lesson_gone());
    };
    let Some(who) = who_of(&lesson) else {
        db.end_draft(config.id).await?;
        return Ok(lesson_gone());
    };
    let Some(url) = msg.text().and_then(parse_link) else {
        return Ok(Screen::new(
            "Это не ссылка. Пришлите ссылку, которая начинается с https://",
            InlineKeyboardMarkup::new([vec![button(
                "Готово",
                Action::MaterialsDone { lesson_id },
            )]]),
        ));
    };
    if !db.set_stream_url(who, Some(url.as_str())).await? {
        db.end_draft(config.id).await?;
        return Ok(back_to_lesson("Ученик или группа не найдены", lesson_id));
    }
    db.end_draft(config.id).await?;
    let mut card = lesson_screen(config, db, lesson_id).await?;
    card.text = format!("Ссылка сохранена\n{}", card.text);
    Ok(card)
}

/// Ссылка из текста сообщения: http или https, без пробелов, с доменом вида `a.b`.
/// Telegram не принимает в кнопке `localhost`, IP-адреса и хосты без точки.
fn parse_link(text: &str) -> Option<Url> {
    let text = text.trim();
    if text.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(text).ok()?;
    let web = matches!(url.scheme(), "http" | "https");
    (web && url.domain().is_some_and(|d| d.contains('.'))).then_some(url)
}

/// Кнопка-ссылка. `None`, если сохранённая ссылка больше не разбирается:
/// плохая ссылка не должна ломать напоминание.
pub fn join_button(url: &str, label: impl Into<String>) -> Option<InlineKeyboardButton> {
    let url = parse_link(url)?;
    Some(InlineKeyboardButton::url(label, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_link_accepts_http_and_https_only() {
        assert!(parse_link("https://zoom.us/j/1").is_some());
        assert!(parse_link("  http://example.com/room  ").is_some());
        assert!(parse_link("zoom.us/j/1").is_none());
        assert!(parse_link("ftp://example.com/file").is_none());
        assert!(parse_link("https://zoom.us/j/1 пароль 123").is_none());
        assert!(parse_link("").is_none());
    }

    #[test]
    fn parse_link_rejects_hosts_telegram_cannot_open() {
        assert!(parse_link("https://localhost/room").is_none());
        assert!(parse_link("https://zoom").is_none());
        assert!(parse_link("http://10.0.0.1/room").is_none());
        assert!(parse_link("http://[::1]/room").is_none());
    }

    #[test]
    fn join_button_skips_bad_link() {
        let button = join_button("https://zoom.us/j/1", "🎥 Подключиться").unwrap();
        assert_eq!(button.text, "🎥 Подключиться");
        assert!(join_button("not a link", "x").is_none());
    }
}
