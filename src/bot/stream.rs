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
use crate::service::{Refusal, people};
use anyhow::Result;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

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
    // Ученика или группы может уже не быть: экран ниже покажет урок как есть.
    let _ = people::set_stream_url(db, who, None).await?;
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
    let again =
        || InlineKeyboardMarkup::new([vec![button("Готово", Action::MaterialsDone { lesson_id })]]);
    let Some(text) = msg.text() else {
        return Ok(Screen::new(people::NOT_A_LINK, again()));
    };
    match people::set_stream_url(db, who, Some(text)).await? {
        Ok(_) => {}
        Err(Refusal::NotFound(reason)) => {
            db.end_draft(config.id).await?;
            return Ok(back_to_lesson(reason, lesson_id));
        }
        Err(refusal) => return Ok(Screen::new(refusal.text(), again())),
    }
    db.end_draft(config.id).await?;
    let mut card = lesson_screen(config, db, lesson_id).await?;
    card.text = format!("Ссылка сохранена\n{}", card.text);
    Ok(card)
}

/// Кнопка-ссылка. `None`, если сохранённая ссылка больше не разбирается:
/// плохая ссылка не должна ломать напоминание.
pub fn join_button(url: &str, label: impl Into<String>) -> Option<InlineKeyboardButton> {
    let url = people::parse_link(url)?;
    Some(InlineKeyboardButton::url(label, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn join_button_skips_bad_link() {
        let button = join_button("https://zoom.us/j/1", "🎥 Подключиться").unwrap();
        assert_eq!(button.text, "🎥 Подключиться");
        assert!(join_button("not a link", "x").is_none());
    }
}
