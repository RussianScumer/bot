use crate::models::{Material, MaterialKind};
use crate::storage;
use std::path::Path;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardMarkup, InputFile},
};

/// Пишет пользователю в личный чат: там id чата совпадает с id пользователя.
///
/// Недошедшее сообщение (пользователь заблокировал бота) не ошибка для вызывающего:
/// урок или ученик уже сохранены. Поэтому ошибка только логируется, а `false`
/// позволяет сказать репетитору, что сообщение не доставлено.
pub async fn send(bot: &Bot, user_id: i64, text: impl Into<String>) -> bool {
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    match bot.send_message(ChatId(user_id), text).await {
        Ok(_) => true,
        Err(err) => {
            log::warn!("Не удалось отправить сообщение {user_id}: {err}");
            false
        }
    }
}

/// Как `send`, но одно сообщение нескольким пользователям по очереди. `true`, если
/// дошло всем; пустой список — тоже `true`.
pub async fn send_all(bot: &Bot, user_ids: &[i64], text: &str) -> bool {
    let mut delivered = true;
    for &user_id in user_ids {
        delivered &= send(bot, user_id, text).await;
    }
    delivered
}

/// Как `send`, но с кнопками под сообщением.
pub async fn send_with(
    bot: &Bot,
    user_id: i64,
    text: impl Into<String>,
    keyboard: InlineKeyboardMarkup,
) -> bool {
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    match bot
        .send_message(ChatId(user_id), text)
        .reply_markup(keyboard)
        .await
    {
        Ok(_) => true,
        Err(err) => {
            log::warn!("Не удалось отправить сообщение {user_id}: {err}");
            false
        }
    }
}

/// Как `send_with`, но фото с диска (`uploads_dir`) с подписью; кнопки необязательны.
/// Ошибки только логирует; `false`, если не дошло. Отрицательный id — пропуск (`true`).
pub async fn send_photo_with(
    bot: &Bot,
    uploads_dir: &Path,
    user_id: i64,
    name: &str,
    caption: String,
    keyboard: Option<InlineKeyboardMarkup>,
) -> bool {
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    let mut request = bot
        .send_photo(ChatId(user_id), InputFile::file(storage::path(uploads_dir, name)))
        .caption(caption);
    if let Some(keyboard) = keyboard {
        request = request.reply_markup(keyboard);
    }
    match request.await {
        Ok(_) => true,
        Err(err) => {
            log::warn!("Не удалось отправить фото {user_id}: {err}");
            false
        }
    }
}

/// Присылает материалы урока по одному сообщению на материал: файлы из Telegram —
/// по `file_id` без скачивания, файлы с диска — загрузкой из `uploads_dir`.
/// Как и `send`, ошибки только логирует; `false`, если не дошёл хотя бы один материал.
pub async fn send_materials(
    bot: &Bot,
    uploads_dir: &Path,
    user_id: i64,
    materials: &[Material],
) -> bool {
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    let mut delivered = true;
    for material in materials {
        if let Err(err) = send_material(bot, uploads_dir, ChatId(user_id), material).await {
            log::warn!(
                "Не удалось отправить материал {} пользователю {user_id}: {err}",
                material.id
            );
            delivered = false;
        }
    }
    delivered
}

async fn send_material(
    bot: &Bot,
    uploads_dir: &Path,
    chat: ChatId,
    material: &Material,
) -> ResponseResult<()> {
    let text = material.text.clone().unwrap_or_default();
    let file = match (&material.path, &material.file_id) {
        (Some(name), _) => InputFile::file(storage::path(uploads_dir, name)),
        (None, Some(file_id)) => InputFile::file_id(file_id.clone()),
        (None, None) => {
            // Текст. База не даёт сохранить файл без `file_id` или `path`,
            // так что сюда попадает только он.
            bot.send_message(chat, text).await?;
            return Ok(());
        }
    };
    match material.kind {
        MaterialKind::Text | MaterialKind::Document => {
            bot.send_document(chat, file).caption(text).await?;
        }
        MaterialKind::Photo => {
            bot.send_photo(chat, file).caption(text).await?;
        }
        MaterialKind::Video => {
            bot.send_video(chat, file).caption(text).await?;
        }
        MaterialKind::Audio => {
            bot.send_audio(chat, file).caption(text).await?;
        }
        MaterialKind::Voice => {
            bot.send_voice(chat, file).caption(text).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing;

    #[tokio::test]
    async fn sends_local_file_and_text() {
        let dir = std::env::temp_dir().join(format!("bot-test-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stored = storage::save(&dir, b"local-file-data").await.unwrap();
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::telegram_stub().await);

        let disk = Material {
            id: 1,
            kind: MaterialKind::Document,
            file_id: None,
            text: Some("подпись".to_string()),
            path: Some(stored.name.clone()),
            filename: Some("файл.pdf".to_string()),
            mime: Some("application/pdf".to_string()),
            size: Some(stored.size as i64),
        };
        let text = Material {
            id: 2,
            kind: MaterialKind::Text,
            file_id: None,
            text: Some("Просто текст".to_string()),
            path: None,
            filename: None,
            mime: None,
            size: None,
        };
        // Файл с диска и текст доходят до поддельного Bot API.
        assert!(send_materials(&bot, &dir, 42, &[disk.clone(), text]).await);

        // Telegram-файл по-прежнему уходит по file_id.
        let telegram = Material {
            id: 3,
            kind: MaterialKind::Photo,
            file_id: Some("tg-photo".to_string()),
            text: None,
            path: None,
            filename: None,
            mime: None,
            size: None,
        };
        assert!(send_materials(&bot, &dir, 42, &[telegram]).await);

        // Без файла на диске отправка не удаётся: значит, путь на диске
        // действительно загружается, а не подменяется чем-то другим.
        storage::remove(&dir, &stored.name).await.unwrap();
        assert!(!send_materials(&bot, &dir, 42, &[disk]).await);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn send_photo_with_uploads_file_and_caption() {
        use teloxide::types::InlineKeyboardButton;
        let dir =
            std::env::temp_dir().join(format!("bot-test-notify-photo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stored = storage::save(&dir, b"qr-bytes").await.unwrap();
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::telegram_stub().await);
        let keyboard =
            InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback("Кнопка", "x")]]);

        // Фото с диска, подпись и кнопки доходят до поддельного Bot API.
        assert!(
            send_photo_with(&bot, &dir, 42, &stored.name, "подпись".to_string(), Some(keyboard))
                .await
        );
        // Без кнопок — тоже доставляется.
        assert!(
            send_photo_with(&bot, &dir, 42, &stored.name, "подпись".to_string(), None).await
        );
        // Файла на диске нет: отправка не удаётся — путь действительно загружается.
        storage::remove(&dir, &stored.name).await.unwrap();
        assert!(
            !send_photo_with(&bot, &dir, 42, &stored.name, "подпись".to_string(), None).await
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn web_only_recipients_skip_silently() {
        use teloxide::types::InlineKeyboardButton;

        // Bot API недоступен: любая реальная отправка вернула бы false,
        // поэтому true для отрицательного id доказывает, что вызова не было.
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let keyboard =
            InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback("Кнопка", "x")]]);
        // Материал, который не смог бы уйти: файла нет и каталога нет.
        let material = Material {
            id: 1,
            kind: MaterialKind::Document,
            file_id: None,
            text: None,
            path: Some("нет-такого-файла.pdf".to_string()),
            filename: None,
            mime: None,
            size: None,
        };

        assert!(send(&bot, -1, "текст").await);
        assert!(send_with(&bot, -2, "текст", keyboard).await);
        assert!(
            send_materials(&bot, Path::new("/nonexistent-notify-dir"), -3, &[material]).await
        );
        assert!(
            send_photo_with(&bot, Path::new("/nonexistent-notify-dir"), -4,
                "нет-такого-файла.png", "подпись".to_string(), None).await
        );
        assert!(send_all(&bot, &[-1, -2], "текст").await);

        // Контроль: положительный id действительно пытается отправить и получает false.
        assert!(!send(&bot, 42, "текст").await);
        assert!(!send_all(&bot, &[42, -1], "текст").await);
    }
}
