//! Состав групп: список учеников с галочками, добавление и удаление участника
//! с сообщением ученику, имена участников для карточки урока.
//!
//! Как и в `flow`, всё состояние лежит в `callback_data`.

use super::flow::Screen;
use super::keyboards::{button, none};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::schedule::week_start;
use crate::service::{Refusal, group_title, people};
use anyhow::Result;
use chrono::NaiveDate;
use teloxide::{prelude::*, types::InlineKeyboardMarkup};

/// Состав группы с галочками: первый экран после «👥 Состав».
pub(super) async fn members_screen(config: &Config, db: &Db, group_id: i64) -> Result<Screen> {
    checklist(db, group_id, this_monday(config), None).await
}

fn this_monday(config: &Config) -> NaiveDate {
    week_start(config.now().date_naive())
}

async fn checklist(
    db: &Db,
    group_id: i64,
    monday: NaiveDate,
    note: Option<String>,
) -> Result<Screen> {
    let Some(group) = db.group_by_id(group_id).await? else {
        return Ok(group_gone());
    };
    let members = db.group_member_ids(group.id).await?;
    let students = db.active_students().await?;
    let buttons: Vec<_> = students
        .iter()
        .map(|s| {
            let label = if members.contains(&s.id) {
                format!("✅ {}", s.name)
            } else {
                s.name.clone()
            };
            button(
                label,
                Action::ToggleMember {
                    group_id: group.id,
                    student_id: s.id,
                },
            )
        })
        .collect();
    let mut rows: Vec<_> = buttons.chunks(2).map(<[_]>::to_vec).collect();
    rows.push(vec![button("Готово", Action::Week { monday })]);

    let hint = if students.is_empty() {
        "Учеников пока нет. Добавьте ученика: /addstudent"
    } else {
        "Нажмите на ученика, чтобы добавить или убрать"
    };
    let mut lines = vec![
        format!("{}: состав группы", group_title(&group.name)),
        hint.to_string(),
    ];
    if let Some(note) = note {
        lines.push(String::new());
        lines.push(note);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

fn group_gone() -> Screen {
    Screen::new(people::GROUP_GONE, none())
}

/// Добавляет ученика в группу или убирает, пишет ему об этом и снова показывает состав.
pub(super) async fn toggle(
    bot: &Bot,
    config: &Config,
    db: &Db,
    group_id: i64,
    student_id: i64,
) -> Result<Screen> {
    let monday = this_monday(config);
    let note = match people::toggle_member(bot, config, db, group_id, student_id).await? {
        Ok(membership) => membership.note(),
        Err(Refusal::NotFound(people::GROUP_GONE)) => return Ok(group_gone()),
        Err(refusal) => refusal.text(),
    };
    checklist(db, group_id, monday, Some(note)).await
}

/// Имена активных участников по алфавиту: неактивные уроков не получают.
pub(super) async fn member_names(db: &Db, group_id: i64) -> Result<Vec<String>> {
    let ids = db.group_member_ids(group_id).await?;
    Ok(db
        .active_students()
        .await?
        .into_iter()
        .filter(|s| ids.contains(&s.id))
        .map(|s| s.name)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::User;
    use teloxide::types::InlineKeyboardButtonKind;

    #[tokio::test]
    async fn checklist_marks_members() {
        let path =
            std::env::temp_dir().join(format!("bot-test-groups-screen-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let mut students = Vec::new();
        for (id, name) in [(1001, "Иван"), (1002, "Пётр"), (1003, "Анна")] {
            db.upsert_user(&User {
                id,
                username: None,
                name: name.to_string(),
            })
            .await
            .unwrap();
            students.push(db.add_student(id, name, None).await.unwrap());
        }
        let (ivan, petr, anna) = (&students[0], &students[1], &students[2]);
        db.deactivate_student(1003).await.unwrap();
        let group = db.upsert_group("Python").await.unwrap();
        db.toggle_member(group.id, ivan.id).await.unwrap();
        db.toggle_member(group.id, anna.id).await.unwrap();

        let monday = NaiveDate::from_ymd_opt(2026, 11, 2).unwrap();
        let screen = checklist(&db, group.id, monday, None).await.unwrap();
        let buttons: Vec<(String, String)> = screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(data) => (b.text.clone(), data.clone()),
                other => panic!("не кнопка с данными: {other:?}"),
            })
            .collect();
        assert_eq!(
            buttons,
            [
                (
                    "✅ Иван".to_string(),
                    format!("tg:{}:{}", group.id, ivan.id)
                ),
                ("Пётр".to_string(), format!("tg:{}:{}", group.id, petr.id)),
                ("Готово".to_string(), "wk:20261102".to_string()),
            ]
        );
        let header = "👥 Python: состав группы\nНажмите на ученика, чтобы добавить или убрать";
        assert_eq!(screen.text, header);

        let noted = checklist(&db, group.id, monday, Some("Убран: Пётр".to_string()))
            .await
            .unwrap();
        assert_eq!(noted.text, format!("{header}\n\nУбран: Пётр"));

        assert_eq!(
            member_names(&db, group.id).await.unwrap(),
            ["Иван".to_string()]
        );
        let gone = checklist(&db, group.id + 1000, monday, None).await.unwrap();
        assert_eq!(gone.text, "Группы нет в списке");
        let _ = std::fs::remove_file(&path);
    }
}
