//! Материалы к уроку: комментарий и файлы, которые ученик и репетитор получат вместе
//! с первым напоминанием.
//!
//! Репетитор нажимает «📎 Материалы» у урока, и всё, что он пришлёт боту до «Готово»,
//! прикрепляется к этому уроку. Какой урок сейчас пополняется, лежит в базе
//! (`material_drafts`): текст и файлы в `callback_data` не помещаются.

use super::commands::{PARENT_HINT, STRANGER_HINT, STUDENT_HINT};
use super::flow::Screen;
use super::keyboards::button;
use super::lessons::{back_to_lesson, lesson_gone, lesson_screen};
use super::role::Role;
use super::stream;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{DraftKind, MaterialKind, Student};
use crate::service::{Refusal, lessons, locked, now_utc};
use crate::text;
use anyhow::Result;
use std::sync::Arc;
use teloxide::{prelude::*, types::InlineKeyboardMarkup};

/// Экран прикрепления: следующие сообщения репетитора пойдут к этому уроку.
pub async fn attach_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    notice: Option<&str>,
) -> Result<Screen> {
    let lesson = match lessons::start_materials(config, db, lesson_id).await? {
        Ok(lesson) => lesson,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let count = db.material_count(lesson_id).await?;

    let mut lines = Vec::new();
    if let Some(notice) = notice {
        lines.push(notice.to_string());
    }
    lines.push(format!(
        "📎 Материалы к уроку: {}, {}",
        lesson.title,
        text::moment(config.local(lesson.starts_at))
    ));
    lines.push(
        "Пришлите комментарий или файлы: документы, фото, видео, аудио, голосовые. \
         Ученик получит их вместе с первым напоминанием."
            .to_string(),
    );
    lines.push(format!("Прикреплено: {count}"));
    Ok(Screen::new(lines.join("\n"), keyboard(lesson_id, count)))
}

/// «Готово»: сообщения больше не прикрепляются, показывается карточка урока.
pub async fn done(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    db.end_draft(config.id).await?;
    lesson_screen(config, db, lesson_id).await
}

/// Удаляет материалы урока, ещё не прошедшего и не отменённого, вместе с файлами на диске.
pub async fn clear(config: &Config, db: &Db, lesson_id: i64) -> Result<Screen> {
    let removed = match lessons::clear_materials(config, db, lesson_id).await? {
        Ok(removed) => removed,
        Err(Refusal::NotFound(_)) => return Ok(lesson_gone()),
        Err(refusal) => return Ok(back_to_lesson(&refusal.text(), lesson_id)),
    };
    let notice = text::count(removed as usize, ["материал", "материала", "материалов"]);
    attach_screen(config, db, lesson_id, Some(&format!("Удалено: {notice}"))).await
}

/// Присылает материалы урока репетитору или ученику урока (`student`).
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
        match lessons::send_materials(bot, config, db, user_id, student, lesson_id).await? {
            Ok(reply) => reply.message.to_string(),
            Err(refusal) => refusal.text(),
        },
    )
}

/// Сообщение без команды. Если репетитор прикрепляет материалы или задание,
/// сохраняет его к уроку; если ученик сдаёт работу — сохраняет работу.
/// Иначе в личном чате подсказывает, куда смотреть, чтобы сообщение не пропало молча.
pub async fn on_message(bot: Bot, msg: Message, config: Arc<Config>, db: Db) -> ResponseResult<()> {
    let Some(from) = &msg.from else {
        return Ok(());
    };
    // Неизвестная команда тоже попадает сюда: это не материал, и подсказка ей не нужна.
    if msg.text().is_some_and(|t| t.starts_with('/')) {
        return Ok(());
    }
    let user_id = from.id.0 as i64;
    if config.is_admin(user_id) {
        let reply = attach(&config, &db, &msg).await.unwrap_or_else(|err| {
            log::error!("Не удалось сохранить материал: {err:#}");
            Some(Screen::new(
                "Что-то пошло не так, попробуйте ещё раз",
                InlineKeyboardMarkup::default(),
            ))
        });
        if let Some(reply) = reply {
            bot.send_message(msg.chat.id, reply.text)
                .reply_markup(reply.keyboard)
                .await?;
            return Ok(());
        }
    }
    if !msg.chat.is_private() {
        return Ok(());
    }
    let role = match Role::of(&config, &db, user_id).await {
        Ok(role) => role,
        Err(err) => {
            log::error!("Не удалось найти ученика {}: {err:#}", from.id);
            return Ok(());
        }
    };
    // Ученик с живым черновиком сдачи присылает работы к уроку.
    if let Role::Student(student) = &role {
        let reply = super::homework::attach_submission(&config, &db, student, &msg)
            .await
            .unwrap_or_else(|err| {
                log::error!("Не удалось сохранить работу: {err:#}");
                Some(Screen::new(
                    "Что-то пошло не так, попробуйте ещё раз",
                    InlineKeyboardMarkup::default(),
                ))
            });
        if let Some(reply) = reply {
            bot.send_message(msg.chat.id, reply.text)
                .reply_markup(reply.keyboard)
                .await?;
            return Ok(());
        }
    }
    bot.send_message(msg.chat.id, hint(&role)).await?;
    Ok(())
}

/// Подсказка в ответ на сообщение, которое бот не может обработать.
fn hint(role: &Role) -> &'static str {
    match role {
        Role::Tutor => "Сообщение не прикреплено ни к одному уроку. Команды: /help",
        Role::Student(_) => STUDENT_HINT,
        Role::Parent(_) => PARENT_HINT,
        Role::Stranger => STRANGER_HINT,
    }
}

/// Сохраняет сообщение репетитора из черновика: материал, ссылку, задание ДЗ или длительность урока.
/// `None` — черновика нет, отвечать не нужно.
async fn attach(config: &Config, db: &Db, msg: &Message) -> Result<Option<Screen>> {
    let Some((lesson_id, kind)) = db.draft(config.id, now_utc(config)).await? else {
        return Ok(None);
    };
    match kind {
        DraftKind::Link => return stream::save(config, db, lesson_id, msg).await.map(Some),
        DraftKind::Homework => {
            return super::homework::attach(config, db, lesson_id, msg).await;
        }
        DraftKind::Duration => {
            return super::duration::save_minutes(config, db, lesson_id, msg)
                .await
                .map(Some);
        }
        // Черновик сдачи бывает только у ученика, не у репетитора.
        DraftKind::Submission => return Ok(None),
        DraftKind::Materials => {}
    }
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(config.id).await?;
        return Ok(Some(lesson_gone()));
    };
    if let Some(reason) = locked(config, &lesson) {
        db.end_draft(config.id).await?;
        return Ok(Some(back_to_lesson(
            &format!("{reason}, материал не сохранён"),
            lesson_id,
        )));
    }
    let Some((kind, file_id, text)) = material_of(msg) else {
        return Ok(Some(Screen::new(
            "Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, \
             аудио или голосовое",
            keyboard(lesson_id, db.material_count(lesson_id).await?),
        )));
    };
    let count = db
        .add_material(lesson_id, kind, file_id, text, now_utc(config))
        .await?;
    // Пока репетитор присылает материалы, черновик не истекает.
    db.start_draft(
        config.id,
        lesson_id,
        DraftKind::Materials,
        lessons::draft_expires(config),
    )
    .await?;
    Ok(Some(Screen::new(
        format!(
            "📎 Добавлено к уроку {}, {}. Всего: {count}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        keyboard(lesson_id, count),
    )))
}

/// Тип, `file_id` и текст материала из сообщения; `None`, если сообщение не текст
/// и не файл подходящего типа. Из фото берётся самый большой размер.
pub(super) fn material_of(msg: &Message) -> Option<(MaterialKind, Option<&str>, Option<&str>)> {
    if let Some(text) = msg.text() {
        return Some((MaterialKind::Text, None, Some(text)));
    }
    let (kind, file_id) = if let Some(document) = msg.document() {
        (MaterialKind::Document, &document.file.id)
    } else if let Some(photo) = msg.photo().and_then(<[_]>::last) {
        (MaterialKind::Photo, &photo.file.id)
    } else if let Some(video) = msg.video() {
        (MaterialKind::Video, &video.file.id)
    } else if let Some(audio) = msg.audio() {
        (MaterialKind::Audio, &audio.file.id)
    } else if let Some(voice) = msg.voice() {
        (MaterialKind::Voice, &voice.file.id)
    } else {
        return None;
    };
    Some((kind, Some(file_id.as_str()), msg.caption()))
}

fn keyboard(lesson_id: i64, count: i64) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button("Готово", Action::MaterialsDone { lesson_id })]];
    if count > 0 {
        rows.push(vec![
            button("Показать", Action::ShowMaterials { lesson_id }),
            button("Очистить", Action::ClearMaterials { lesson_id }),
        ]);
    }
    InlineKeyboardMarkup::new(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Parent, PaymentMode, ReminderRecipient};

    #[test]
    fn hint_by_role() {
        assert_eq!(
            hint(&Role::Tutor),
            "Сообщение не прикреплено ни к одному уроку. Команды: /help"
        );
        let student = Student {
            id: 1,
            user_id: 1001,
            name: "Иван".to_string(),
            note: None,
            active: true,
            price: None,
            lesson_minutes: None,
            payment_mode_individual: PaymentMode::Package,
            payment_mode_group: PaymentMode::Package,
            payment_reminder_recipient: ReminderRecipient::Student,
        };
        assert_eq!(
            hint(&Role::Student(student)),
            "Ваши ближайшие уроки и кнопка «Не смогу» — в /my"
        );
        let parent = Parent {
            id: 1,
            user_id: 2001,
            name: "Ольга".to_string(),
            active: true,
        };
        assert_eq!(hint(&Role::Parent(parent)), "Дети: /children");
        assert_eq!(
            hint(&Role::Stranger),
            "Чтобы записаться к репетитору, попросите у него ссылку-приглашение"
        );
    }
}
