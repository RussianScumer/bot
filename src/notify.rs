use crate::config::Config;
use crate::models::{Material, MaterialKind};
use crate::push;
use crate::rich::Notice;
use crate::storage;
use std::path::Path;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButtonKind, InlineKeyboardMarkup, InputFile, ParseMode},
};

/// Пишет пользователю в личный чат: там id чата совпадает с id пользователя.
///
/// Недошедшее сообщение (пользователь заблокировал бота) не ошибка для вызывающего:
/// урок или ученик уже сохранены. Поэтому ошибка только логируется, а `false`
/// позволяет сказать репетитору, что сообщение не доставлено.
pub async fn send(bot: &Bot, user_id: i64, text: impl Into<Notice>) -> bool {
    let notice = text.into();
    // Push всем устройствам ученика, включая web (отрицательный id): до раннего возврата.
    push::fanout(user_id, &notice.plain, "/");
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    let rich = notice.html.is_some();
    let mut request =
        bot.send_message(ChatId(user_id), notice.html.as_deref().unwrap_or(&notice.plain));
    if rich {
        request = request.parse_mode(ParseMode::Html);
    }
    match request.await {
        Ok(_) => true,
        Err(_) => {
            log::warn!("Не удалось отправить сообщение {user_id}: ошибка Telegram");
            false
        }
    }
}

/// Как `send`, но одно сообщение нескольким пользователям по очереди. `true`, если
/// дошло всем; пустой список — тоже `true`.
pub async fn send_all(bot: &Bot, user_ids: &[i64], text: impl Into<Notice>) -> bool {
    let notice = text.into();
    let mut delivered = true;
    for &user_id in user_ids {
        delivered &= send(bot, user_id, &notice).await;
    }
    delivered
}

/// Как `send`, но с кнопками под сообщением.
pub async fn send_with(
    bot: &Bot,
    user_id: i64,
    text: impl Into<Notice>,
    keyboard: InlineKeyboardMarkup,
) -> bool {
    let notice = text.into();
    // Push до раннего возврата; маршрут — из первой кнопки ls:.
    push::fanout(user_id, &notice.plain, &push_route(Some(&keyboard)));
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    let rich = notice.html.is_some();
    let mut request = bot
        .send_message(ChatId(user_id), notice.html.as_deref().unwrap_or(&notice.plain))
        .reply_markup(keyboard);
    if rich {
        request = request.parse_mode(ParseMode::Html);
    }
    match request.await {
        Ok(_) => true,
        Err(_) => {
            log::warn!("Не удалось отправить сообщение {user_id}: ошибка Telegram");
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
    caption: impl Into<Notice>,
    keyboard: Option<InlineKeyboardMarkup>,
) -> bool {
    let notice = caption.into();
    // Push до раннего возврата; текст уведомления — подпись, маршрут — из кнопок.
    push::fanout(user_id, &notice.plain, &push_route(keyboard.as_ref()));
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    let rich = notice.html.is_some();
    let mut request = bot
        .send_photo(ChatId(user_id), InputFile::file(storage::path(uploads_dir, name)))
        .caption(notice.html.as_deref().unwrap_or(&notice.plain));
    if let Some(keyboard) = keyboard {
        request = request.reply_markup(keyboard);
    }
    if rich {
        request = request.parse_mode(ParseMode::Html);
    }
    match request.await {
        Ok(_) => true,
        Err(_) => {
            log::warn!("Не удалось отправить фото {user_id}: ошибка Telegram");
            false
        }
    }
}

/// Маршрут push-уведомления: первая кнопка с callback_data `ls:<id>` → `/lesson/<id>`,
/// иначе `/`. Кнопки создаёт наш же код (`Action::OpenLesson`, src/callback.rs).
fn push_route(keyboard: Option<&InlineKeyboardMarkup>) -> String {
    keyboard
        .into_iter()
        .flat_map(|k| k.inline_keyboard.iter().flatten())
        .find_map(|button| match &button.kind {
            InlineKeyboardButtonKind::CallbackData(data) => {
                data.strip_prefix("ls:").map(|id| format!("/lesson/{id}"))
            }
            _ => None,
        })
        .unwrap_or_else(|| "/".to_string())
}

/// Присылает материалы урока по одному сообщению на материал: файлы из Telegram —
/// по `file_id` без скачивания, файлы с диска — загрузкой из `uploads_dir`.
/// Как и `send`, ошибки только логирует; `false`, если не дошёл хотя бы один материал.
pub async fn send_materials(
    bot: &Bot,
    config: &Config,
    user_id: i64,
    lesson_id: i64,
    materials: &[Material],
) -> bool {
    // Ученик без Telegram (отрицательный id): уведомлений нет, пропуск считаем доставкой.
    if user_id < 0 { return true; }
    let mut delivered = true;
    for material in materials {
        let result = if let Some(url) = config.lesson_browser_url(lesson_id, user_id == config.id)
            && material.path.is_some()
            && material
                .size
                .is_some_and(|size| size > storage::MAX_SIZE as i64)
        {
            let name = material.filename.as_deref().unwrap_or("Файл");
            let caption = material.text.as_deref().unwrap_or_default();
            let message = if caption.is_empty() {
                format!("{name}\nСкачать на сайте: {url}")
            } else {
                format!("{name}\n{caption}\nСкачать на сайте: {url}")
            };
            bot.send_message(ChatId(user_id), message).await.map(|_| ())
        } else {
            send_material(bot, &config.uploads_dir, ChatId(user_id), material).await
        };
        if result.is_err() {
            log::warn!(
                "Не удалось отправить материал {} пользователю {user_id}: ошибка Telegram",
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
        (None, Some(file_id)) => {
            InputFile::file_id(teloxide::types::FileId(file_id.clone()))
        }
        (None, None) => {
            // Текст. База не даёт сохранить файл без `file_id` или `path`,
            // так что сюда попадает только он.
            bot.send_message(chat, text).await?;
            return Ok(());
        }
    };
    match material.kind {
        // Board — текст без файла: до match доходит только текст, ветка нужна
        // для полноты.
        MaterialKind::Text | MaterialKind::Document | MaterialKind::Board => {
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
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn sends_local_file_and_text() {
        let dir = std::env::temp_dir().join(format!("bot-test-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stored = storage::save(&dir, b"local-file-data").await.unwrap();
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::telegram_stub().await);
        let mut config = testing::config();
        config.uploads_dir = dir.clone();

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
        assert!(send_materials(&bot, &config, 42, 1, &[disk.clone(), text]).await);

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
        assert!(send_materials(&bot, &config, 42, 1, &[telegram]).await);

        // Без файла на диске отправка не удаётся: значит, путь на диске
        // действительно загружается, а не подменяется чем-то другим.
        storage::remove(&dir, &stored.name).await.unwrap();
        assert!(!send_materials(&bot, &config, 42, 1, &[disk.clone()]).await);
        let large = Material {
            size: Some(storage::MAX_SIZE as i64 + 1),
            ..disk
        };
        assert!(send_materials(&bot, &config, 42, 1, &[large]).await);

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
    async fn rich_notices_use_html() {
        use teloxide::types::InlineKeyboardButton;

        let log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let url = testing::send_stub(log.clone()).await;
        let bot = Bot::new(testing::TOKEN).set_api_url(url);

        // Rich: уходит html с parse_mode, plain остаётся для push/старых клиентов.
        assert!(
            send(
                &bot,
                42,
                Notice::rich(
                    "17:00",
                    "<tg-time unix=\"1793725200\" format=\"t\">17:00</tg-time>",
                ),
            )
            .await
        );
        let entry = log.lock().unwrap()[0].clone();
        assert_eq!(
            entry["text"],
            json!("<tg-time unix=\"1793725200\" format=\"t\">17:00</tg-time>")
        );
        assert_eq!(entry["parse_mode"], json!("HTML"));

        // Plain: текст как есть, поля parse_mode нет.
        assert!(send(&bot, 42, "просто").await);
        let entry = log.lock().unwrap()[1].clone();
        assert_eq!(entry["text"], json!("просто"));
        assert!(entry.get("parse_mode").is_none());

        // send_with идёт тем же путём и сохраняет кнопки.
        let keyboard =
            InlineKeyboardMarkup::new([vec![InlineKeyboardButton::callback("Кнопка", "x")]]);
        assert!(send_with(&bot, 42, Notice::rich("plain", "<b>html</b>"), keyboard).await);
        let entry = log.lock().unwrap()[2].clone();
        assert_eq!(entry["text"], json!("<b>html</b>"));
        assert_eq!(entry["parse_mode"], json!("HTML"));
        assert!(entry.get("reply_markup").is_some());
    }

    #[tokio::test]
    async fn rich_photo_caption_sets_parse_mode() {
        let dir = std::env::temp_dir()
            .join(format!("bot-test-notify-rich-photo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stored = storage::save(&dir, b"photo-bytes").await.unwrap();
        let log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let url = testing::send_stub(log.clone()).await;
        let bot = Bot::new(testing::TOKEN).set_api_url(url);

        assert!(
            send_photo_with(
                &bot,
                &dir,
                42,
                &stored.name,
                Notice::rich("подпись", "<i>подпись</i>"),
                None,
            )
            .await
        );
        let entry = log.lock().unwrap()[0].clone();
        assert_eq!(entry["text"], json!("<i>подпись</i>"));
        assert_eq!(entry["parse_mode"], json!("HTML"));

        assert!(
            send_photo_with(&bot, &dir, 42, &stored.name, "подпись".to_string(), None).await
        );
        let entry = log.lock().unwrap()[1].clone();
        assert_eq!(entry["text"], json!("подпись"));
        assert!(entry.get("parse_mode").is_none());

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
        assert!(send_materials(&bot, &testing::config(), -3, 1, &[material]).await);
        assert!(
            send_photo_with(
                &bot,
                Path::new("/nonexistent-notify-dir"),
                -4,
                "нет-такого-файла.png",
                "подпись".to_string(),
                None
            )
            .await
        );
        assert!(send_all(&bot, &[-1, -2], "текст").await);

        // Контроль: положительный id действительно пытается отправить и получает false.
        assert!(!send(&bot, 42, "текст").await);
        assert!(!send_all(&bot, &[42, -1], "текст").await);
    }

    /// Ждёт n-ю запись отправки FCM (1-based) в журнале заглушки; fanout — fire-and-forget.
    async fn wait_send(log: &Arc<Mutex<Vec<Value>>>, n: usize) -> Value {
        for _ in 0..500 {
            let entry = log
                .lock()
                .unwrap()
                .iter()
                .filter(|v| v.get("send").is_some())
                .nth(n - 1)
                .cloned();
            if let Some(entry) = entry {
                return entry;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("запись FCM #{n} не появилась за 5 секунд");
    }

    #[test]
    fn push_route_from_keyboard() {
        use teloxide::types::InlineKeyboardButton;
        assert_eq!(push_route(None), "/");
        assert_eq!(push_route(Some(&InlineKeyboardMarkup::new([vec![]]))), "/");
        // Не-callback и не-ls кнопки маршрута не дают.
        let other = InlineKeyboardMarkup::new([vec![
            InlineKeyboardButton::url("Сайт", "https://example.ru".parse().unwrap()),
            InlineKeyboardButton::callback("Кнопка", "x"),
        ]]);
        assert_eq!(push_route(Some(&other)), "/");
        // Первая ls:-кнопка выигрывает: порядок строк, затем слева направо.
        let lesson = InlineKeyboardMarkup::new([
            vec![
                InlineKeyboardButton::callback("Другое", "x"),
                InlineKeyboardButton::callback("Урок", "ls:7"),
            ],
            vec![InlineKeyboardButton::callback("Ещё урок", "ls:9")],
        ]);
        assert_eq!(push_route(Some(&lesson)), "/lesson/7");
    }

    #[tokio::test]
    async fn push_fanout_for_web_only_recipients() {
        use crate::models::User;
        use chrono::SubsecRound;
        use serde_json::{Value, json};
        use std::sync::{Arc, Mutex};
        use teloxide::types::InlineKeyboardButton;

        let app = testing::app("notify-push").await;
        let db = &app.state.db;
        let bot = &app.state.bot;
        let log: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
        let base = testing::fcm_stub(log.clone(), testing::TEST_RSA_PUBLIC_KEY).await;

        // 1. Ручка не инициализирована: fanout — no-op, журнал FCM полностью пуст.
        assert!(send(bot, -777, "до инициализации").await);
        assert!(log.lock().unwrap().is_empty());

        // 2. Web-ученик -777 (строка users обязательна: FK) и его устройство.
        db.upsert_user(&User { id: -777, username: None, name: "Веб".into() })
            .await
            .unwrap();
        db.upsert_device("device-777", -777, chrono::Utc::now().trunc_subsecs(0))
            .await
            .unwrap();
        // Единственный тест процесса, ставящий ручку: OnceLock устанавливается один раз.
        crate::push::init_for_tests(
            &testing::service_account_json(),
            &format!("{base}token"),
            base.as_str(),
            db.clone(),
        );

        // 3. send: Telegram пропущен (true), push ушёл на устройство с маршрутом "/".
        assert!(send(bot, -777, "текст push").await);
        let entry = wait_send(&log, 1).await;
        assert_eq!(entry["status"], json!(200));
        assert_eq!(entry["send"]["message"]["token"], json!("device-777"));
        assert_eq!(entry["send"]["message"]["data"]["title"], json!("Приложение"));
        assert_eq!(entry["send"]["message"]["data"]["body"], json!("текст push"));
        assert_eq!(entry["send"]["message"]["data"]["route"], json!("/"));

        // send_with: маршрут из первой ls:-кнопки, текст — тело сообщения.
        let keyboard = InlineKeyboardMarkup::new([vec![
            InlineKeyboardButton::callback("Другое", "x"),
            InlineKeyboardButton::callback("Урок", "ls:42"),
        ]]);
        assert!(send_with(bot, -777, "с кнопкой", keyboard).await);
        let entry = wait_send(&log, 2).await;
        assert_eq!(entry["send"]["message"]["data"]["body"], json!("с кнопкой"));
        assert_eq!(entry["send"]["message"]["data"]["route"], json!("/lesson/42"));

        // send_photo_with: подпись и маршрут; файла нет — до загрузки дела нет (ранний возврат).
        let keyboard = InlineKeyboardMarkup::new([vec![
            InlineKeyboardButton::callback("Урок", "ls:7"),
        ]]);
        assert!(
            send_photo_with(bot, Path::new("/nonexistent-notify-push"), -777,
                "нет-такого-файла.png", "фото push".to_string(), Some(keyboard)).await
        );
        let entry = wait_send(&log, 3).await;
        assert_eq!(entry["send"]["message"]["data"]["body"], json!("фото push"));
        assert_eq!(entry["send"]["message"]["data"]["route"], json!("/lesson/7"));

        // Rich-уведомление: в push уходит plain, HTML-теги до FCM не доходят.
        assert!(send(bot, -777, Notice::rich("простой push", "<b>простой push</b>")).await);
        let entry = wait_send(&log, 4).await;
        assert_eq!(entry["send"]["message"]["data"]["body"], json!("простой push"));

        // Ровно четыре отправки: ни одна функция не фанитит дважды, send_all не задваивает.
        assert_eq!(
            log.lock().unwrap().iter().filter(|v| v.get("send").is_some()).count(),
            4
        );
    }
}
