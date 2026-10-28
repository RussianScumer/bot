use crate::models::{Material, MaterialKind};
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

/// Присылает материалы урока по одному сообщению на материал, файлы — по `file_id`,
/// без скачивания. Как и `send`, ошибки только логирует; `false`, если не дошёл
/// хотя бы один материал.
pub async fn send_materials(bot: &Bot, user_id: i64, materials: &[Material]) -> bool {
    let mut delivered = true;
    for material in materials {
        if let Err(err) = send_material(bot, ChatId(user_id), material).await {
            log::warn!(
                "Не удалось отправить материал {} пользователю {user_id}: {err}",
                material.id
            );
            delivered = false;
        }
    }
    delivered
}

async fn send_material(bot: &Bot, chat: ChatId, material: &Material) -> ResponseResult<()> {
    let text = material.text.clone().unwrap_or_default();
    let Some(file_id) = material.file_id.clone() else {
        // Текст. База не даёт сохранить файл без `file_id`, так что сюда попадает только он.
        bot.send_message(chat, text).await?;
        return Ok(());
    };
    let file = InputFile::file_id(file_id);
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
