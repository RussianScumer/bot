//! Материалы к уроку: комментарий и файлы, которые ученик и репетитор получат вместе
//! с первым напоминанием.
//!
//! Репетитор нажимает «📎 Материалы» у урока, и всё, что он пришлёт боту до «Готово»,
//! прикрепляется к этому уроку. Какой урок сейчас пополняется, лежит в базе
//! (`material_drafts`): текст и файлы в `callback_data` не помещаются.

use super::commands::{PARENT_HINT, STRANGER_HINT, STUDENT_HINT};
use super::context::AppContext;
use super::flow::Screen;
use super::keyboards::button;
use super::lessons::{back_to_lesson, lesson_gone, lesson_screen};
use super::role::Role;
use super::stream::{self, LinkKind};
use crate::callback::Action;
use crate::config::Config;
use crate::db::{AttachmentTarget, Db, IncomingAttachment};
use crate::models::{DraftKind, MaterialKind, Student};
use crate::service::{Refusal, lessons, locked, now_utc};
use crate::text;
use anyhow::Result;
use teloxide::{
    prelude::*,
    types::{ChatId, InlineKeyboardMarkup},
};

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
pub async fn on_message(bot: Bot, msg: Message, ctx: AppContext) -> ResponseResult<()> {
    let Some(from) = &msg.from else {
        return Ok(());
    };
    let user_id = from.id.0 as i64;
    // Личные черновики и подсказки — только в личке владельца: в группе или
    // чужом чате сообщение не должно читать и менять черновик и отвечать туда.
    if !msg.chat.is_private() || msg.chat.id != ChatId(user_id) {
        return Ok(());
    }
    // Неизвестная команда тоже попадает сюда: это не материал, и подсказка ей не нужна.
    if msg.text().is_some_and(|t| t.starts_with('/')) {
        return Ok(());
    }
    let current = match ctx.resolve(Some(from)).await {
        Ok(current) => current,
        Err(err) => {
            log::error!("Не удалось определить кабинет {user_id}: {err:#}");
            return Ok(());
        }
    };
    let config = current.config;
    let db = current.db;
    let role = current.role;
    // Репетитор прикрепляет материалы или задание; роль уже решена кабинетом.
    if matches!(role, Role::Tutor) {
        let reply = attach(&bot, &config, &db, &msg).await.unwrap_or_else(|err| {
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
    // Посторонний с живым черновиком регистрации отвечает мастеру, а не подсказке.
    if super::registration::on_text(&bot, &msg, &ctx, &role).await? {
        return Ok(());
    }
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

/// Сохраняет сообщение репетитора из черновика: материал, ссылку на трансляцию или доску,
/// задание ДЗ или длительность урока. `None` — черновика нет, отвечать не нужно.
async fn attach(bot: &Bot, config: &Config, db: &Db, msg: &Message) -> Result<Option<Screen>> {
    let Some((lesson_id, kind)) = db.draft(config.id, now_utc(config)).await? else {
        return Ok(None);
    };
    match kind {
        DraftKind::Link => {
            return stream::save(config, db, lesson_id, LinkKind::Stream, msg)
                .await
                .map(Some);
        }
        DraftKind::BoardLink => {
            return stream::save(config, db, lesson_id, LinkKind::Board, msg)
                .await
                .map(Some);
        }
        DraftKind::Homework => {
            return super::homework::attach(config, db, lesson_id, msg).await;
        }
        DraftKind::Board => {
            return super::homework::attach_board(bot, config, db, lesson_id, msg)
                .await
                .map(Some);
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
    let Some(attachment) = material_of(msg) else {
        return Ok(Some(Screen::new(
            "Такое сообщение прикрепить нельзя. Подойдут текст, документ, фото, видео, \
             аудио или голосовое",
            keyboard(lesson_id, db.material_count(lesson_id).await?),
        )));
    };
    let notice = web_upload_notice(config, lesson_id, true, &attachment);
    let count = db
        .add_incoming_attachment(
            AttachmentTarget::Materials,
            lesson_id,
            attachment,
            now_utc(config),
        )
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
            "📎 Добавлено к уроку {}, {}. Всего: {count}{notice}",
            lesson.title,
            text::moment(config.local(lesson.starts_at))
        ),
        keyboard(lesson_id, count),
    )))
}

/// Тип, `file_id`, текст и размер материала из сообщения; `None`, если сообщение
/// не текст и не файл подходящего типа. Из фото берётся самый большой размер.
/// `u32::MAX` у размера — заглушка teloxide «размер не пришёл»: считаем неизвестным.
pub(super) fn material_of(msg: &Message) -> Option<IncomingAttachment<'_>> {
    if let Some(text) = msg.text() {
        return Some(IncomingAttachment {
            kind: MaterialKind::Text,
            file_id: None,
            text: Some(text),
            filename: None,
            size: None,
        });
    }
    let (kind, file, filename) = if let Some(document) = msg.document() {
        (
            MaterialKind::Document,
            &document.file,
            document.file_name.as_deref(),
        )
    } else if let Some(photo) = msg.photo().and_then(<[_]>::last) {
        (MaterialKind::Photo, &photo.file, None)
    } else if let Some(video) = msg.video() {
        (MaterialKind::Video, &video.file, video.file_name.as_deref())
    } else if let Some(audio) = msg.audio() {
        (MaterialKind::Audio, &audio.file, audio.file_name.as_deref())
    } else if let Some(voice) = msg.voice() {
        (MaterialKind::Voice, &voice.file, None)
    } else {
        return None;
    };
    Some(IncomingAttachment {
        kind,
        file_id: Some(file.id.0.as_str()),
        text: msg.caption(),
        filename,
        size: reported_size(file),
    })
}

pub(super) fn web_upload_notice(
    config: &Config,
    lesson_id: i64,
    tutor: bool,
    attachment: &IncomingAttachment<'_>,
) -> String {
    if !attachment
        .size
        .is_some_and(crate::storage::exceeds_telegram_download_limit)
    {
        return String::new();
    }
    let notice = "\nФайл больше 20 МБ. Чтобы его можно было скачать в браузере, загрузите оригинал через сайт.";
    match config.lesson_browser_url(lesson_id, tutor) {
        Some(url) => format!("{notice}\n{url}"),
        None => notice.to_owned(),
    }
}

/// Размер файла из Telegram; заглушка teloxide при отсутствии размера — `None`.
fn reported_size(file: &teloxide::types::FileMeta) -> Option<i64> {
    (file.size != u32::MAX).then(|| file.size as i64)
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
    use crate::config::Configs;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{Parent, PaymentMode, ReminderRecipient, Who};
    use crate::web::testing;
    use chrono::TimeDelta;
    use std::sync::{Arc, Mutex};

    /// Общий конфиг процесса: разбираемые списки напоминаний нужны кэшу кабинета.
    fn config() -> Config {
        testing::config().with_behavior(|behavior| {
            behavior.reminders = vec![1440];
            behavior.payment_reminders = vec![3];
            behavior.homework_reminders = vec![24];
        })
    }

    /// Контекст диспетчера для теста: общий конфиг, свой кэш и база без кабинета.
    fn ctx(base: &Arc<Config>, db: &Db) -> AppContext {
        AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone())
    }

    /// Кабинет 1, как на старте: `tutors` и строку `users` создаёт bootstrap.
    async fn seed_tutor(db: &Db) {
        db.bootstrap_owner(testing::TUTOR_ID).await.unwrap();
    }

    /// База на временном файле, как в остальных модулях бота.
    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-materials-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    /// Сообщение с одним полем — для проверки `material_of`.
    fn message(fields: serde_json::Value) -> Message {
        let mut base = serde_json::json!({
            "message_id": 1,
            "from": {"id": 1, "is_bot": false, "first_name": "Репетитор"},
            "chat": {"id": 1, "type": "private", "first_name": "Репетитор"},
            "date": 0,
        });
        for (key, value) in fields.as_object().unwrap() {
            base[key] = value.clone();
        }
        serde_json::from_value(base).unwrap()
    }

    /// Документ в личном чате отправителя: вложение, которое умеет прикрепить бот.
    fn document_message(user_id: i64) -> Message {
        message(serde_json::json!({
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": user_id, "type": "private", "first_name": "Тест"},
            "document": {
                "file_id": "D", "file_unique_id": "U", "file_name": "a.pdf",
                "mime_type": "application/pdf", "file_size": 1234,
            },
        }))
    }

    /// Текстовое сообщение в личном чате отправителя.
    fn text_message(user_id: i64, text: &str) -> Message {
        message(serde_json::json!({
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": user_id, "type": "private", "first_name": "Тест"},
            "text": text,
        }))
    }

    /// Текст в группе: отправитель тот же, но чат общий.
    fn group_text_message(user_id: i64, chat_id: i64, text: &str) -> Message {
        message(serde_json::json!({
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": chat_id, "type": "group", "title": "Группа"},
            "text": text,
        }))
    }

    /// Документ в группе.
    fn group_document_message(user_id: i64, chat_id: i64) -> Message {
        message(serde_json::json!({
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": chat_id, "type": "group", "title": "Группа"},
            "document": {
                "file_id": "D", "file_unique_id": "U", "file_name": "a.pdf",
                "mime_type": "application/pdf", "file_size": 1234,
            },
        }))
    }

    /// Текст в чужом личном чате: чат не принадлежит отправителю.
    fn foreign_text_message(user_id: i64, chat_id: i64, text: &str) -> Message {
        message(serde_json::json!({
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": chat_id, "type": "private", "first_name": "Другой"},
            "text": text,
        }))
    }

    /// Документ в чужом личном чате.
    fn foreign_document_message(user_id: i64, chat_id: i64) -> Message {
        message(serde_json::json!({
            "from": {"id": user_id, "is_bot": false, "first_name": "Тест"},
            "chat": {"id": chat_id, "type": "private", "first_name": "Другой"},
            "document": {
                "file_id": "D", "file_unique_id": "U", "file_name": "a.pdf",
                "mime_type": "application/pdf", "file_size": 1234,
            },
        }))
    }

    #[test]
    fn material_sizes_from_telegram() {
        let document = message(serde_json::json!({
            "document": {
                "file_id": "D", "file_unique_id": "U", "file_name": "a.pdf",
                "mime_type": "application/pdf", "file_size": 12_345_678,
            },
            "caption": "подпись",
        }));
        assert_eq!(
            material_of(&document),
            Some(IncomingAttachment {
                kind: MaterialKind::Document,
                file_id: Some("D"),
                text: Some("подпись"),
                filename: Some("a.pdf"),
                size: Some(12_345_678),
            })
        );

        // Из фото берётся самый большой (последний) размер.
        let photo = message(serde_json::json!({
            "photo": [
                {"file_id": "P1", "file_unique_id": "U1", "width": 10, "height": 10, "file_size": 100},
                {"file_id": "P2", "file_unique_id": "U2", "width": 20, "height": 20, "file_size": 200},
            ],
        }));
        assert_eq!(
            material_of(&photo),
            Some(IncomingAttachment {
                kind: MaterialKind::Photo,
                file_id: Some("P2"),
                text: None,
                filename: None,
                size: Some(200),
            })
        );

        // Размер не пришёл: заглушка teloxide u32::MAX — считаем неизвестным.
        let unknown = message(serde_json::json!({
            "document": {"file_id": "D", "file_unique_id": "U"},
        }));
        assert_eq!(material_of(&unknown).unwrap().size, None);

        // Текст файла и размера не имеет.
        let text = message(serde_json::json!({"text": "привет"}));
        assert_eq!(
            material_of(&text),
            Some(IncomingAttachment {
                kind: MaterialKind::Text,
                file_id: None,
                text: Some("привет"),
                filename: None,
                size: None,
            })
        );
    }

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

    #[tokio::test]
    async fn stranger_file_gets_hint_and_no_attachment() {
        let (db, path) = open("stranger-file").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        on_message(bot, document_message(777), ctx(&base, &db))
            .await
            .unwrap();

        assert_eq!(testing::sent(&log), vec![(777, STRANGER_HINT.to_string())]);
        // Посторонний не прикрепляет файл: черновика у него нет и не появилось.
        assert!(db.draft(777, chrono::Utc::now()).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stranger_signup_text_saves_draft_name() {
        let (db, path) = open("stranger-signup-text").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let now = now_utc(&base);
        db.upsert_user(&crate::models::User {
            id: 777,
            username: None,
            name: "Анна".to_string(),
        })
        .await
        .unwrap();
        db.start_signup_draft(
            777,
            Some("Анна"),
            1,
            "0000000000000001",
            now + TimeDelta::minutes(15),
        )
        .await
        .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        on_message(
            bot,
            text_message(777, "Иван Петров"),
            ctx(&base, &db).with_registration(true),
        )
        .await
        .unwrap();

        let draft = db.signup_draft(777, now).await.unwrap().unwrap();
        assert_eq!(draft.name.as_deref(), Some("Иван Петров"));
        assert_eq!(draft.stage, crate::models::SignupStage::Timezone);
        assert!(
            testing::sent(&log)
                .iter()
                .any(|(_, text)| text.contains("Часовой пояс")),
            "{:?}",
            testing::sent(&log)
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tutor_file_attaches_to_resolved_draft() {
        let (db, path) = open("tutor-file").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let masha = testing::student(&db, 42, "Маша").await;
        let start = testing::tomorrow(&base, 11).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(masha.id),
                &[UtcInterval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;
        // Черновик принадлежит кабинету 1: файл должен уйти в его урок.
        db.start_draft(
            testing::TUTOR_ID,
            id,
            DraftKind::Materials,
            now_utc(&base) + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        on_message(bot, document_message(testing::TUTOR_ID), ctx(&base, &db))
            .await
            .unwrap();

        assert_eq!(db.material_count(id).await.unwrap(), 1);
        let sent = testing::sent(&log);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, testing::TUTOR_ID);
        assert!(sent[0].1.starts_with("📎 Добавлено к уроку"), "{}", sent[0].1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_and_foreign_text_do_not_touch_tutor_draft() {
        let (db, path) = open("tutor-group-foreign").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let masha = testing::student(&db, 42, "Маша").await;
        let start = testing::tomorrow(&base, 11).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(masha.id),
                &[UtcInterval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;
        db.start_draft(
            testing::TUTOR_ID,
            id,
            DraftKind::Materials,
            now_utc(&base) + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        let before = db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap();
        assert_eq!(before, Some((id, DraftKind::Materials)));
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        for msg in [
            group_text_message(testing::TUTOR_ID, -100, "Групповой текст"),
            group_document_message(testing::TUTOR_ID, -100),
            foreign_text_message(testing::TUTOR_ID, 999, "Чужой текст"),
            foreign_document_message(testing::TUTOR_ID, 999),
        ] {
            on_message(bot.clone(), msg, ctx(&base, &db)).await.unwrap();
        }
        assert!(testing::sent(&log).is_empty(), "{:?}", testing::sent(&log));
        assert_eq!(db.material_count(id).await.unwrap(), 0);
        assert_eq!(
            db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap(),
            before
        );

        // В личке владельца поведение прежнее: файл прикрепляется к уроку.
        on_message(
            bot,
            document_message(testing::TUTOR_ID),
            ctx(&base, &db),
        )
        .await
        .unwrap();
        assert_eq!(db.material_count(id).await.unwrap(), 1);
        let sent = testing::sent(&log);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, testing::TUTOR_ID);
        assert!(sent[0].1.starts_with("📎 Добавлено к уроку"), "{}", sent[0].1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_and_foreign_text_do_not_advance_or_clear_other_tutor_drafts() {
        let (db, path) = open("tutor-group-duration").await;
        seed_tutor(&db).await;
        let base = Arc::new(config());
        let masha = testing::student(&db, 42, "Маша").await;
        let start = testing::tomorrow(&base, 11).and_utc();
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(masha.id),
                &[UtcInterval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;
        let ends_before = db.lesson(id).await.unwrap().unwrap().ends_at;
        db.start_draft(
            testing::TUTOR_ID,
            id,
            DraftKind::Duration,
            now_utc(&base) + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        let before = db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap();
        assert_eq!(before, Some((id, DraftKind::Duration)));
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);

        for msg in [
            group_text_message(testing::TUTOR_ID, -100, "90"),
            foreign_text_message(testing::TUTOR_ID, 999, "Не задание"),
        ] {
            on_message(bot.clone(), msg, ctx(&base, &db)).await.unwrap();
        }
        assert!(testing::sent(&log).is_empty(), "{:?}", testing::sent(&log));
        assert_eq!(
            db.draft(testing::TUTOR_ID, now_utc(&base)).await.unwrap(),
            before
        );
        assert_eq!(db.lesson(id).await.unwrap().unwrap().ends_at, ends_before);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
