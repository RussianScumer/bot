//! Напоминания об оплате счёта: за сроки из `PAYMENT_REMINDER_DAYS`.
//!
//! Раз в 15 минут бот смотрит неоплаченные счета активных учеников и отправляет
//! самое близкое к сроку напоминание, которое ещё не уходило. Получатель — по
//! настройке ученика (ученик, ученик с родителем или родитель); если родитель
//! выбран, но не добавлен, напоминание уходит ученику. С QR-кодом реквизитов
//! напоминание уходит фото с подписью, без QR — текстом; в подписи телефон для
//! перевода, под сообщением кнопка в веб-приложение. Что отправлено, хранится
//! в базе, поэтому после перезапуска напоминания не дублируются, а пропущенные
//! за время простоя сводятся к одному, самому свежему.

use crate::config::{Config, Configs};
use crate::db::Db;
use crate::jobs;
use crate::{notify, text};
use crate::models::ReminderRecipient;
use anyhow::Result;
use chrono::NaiveDate;
use std::{sync::Arc, time::Duration};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup, WebAppInfo},
};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);

/// Фоновая задача, работает, пока работает бот.
pub async fn run(bot: Bot, configs: Arc<Configs>, db: Db) {
    let mut ticker = tokio::time::interval(CHECK_EVERY);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        if let Err(err) = tick(&bot, &configs, &db).await {
            log::error!("Не удалось разослать напоминания об оплате: {err:#}");
        }
    }
}

/// Один проход по кабинетам. Ошибка кабинета логируется и не мешает другим;
/// ошибка списка кабинетов общая для тика.
pub(crate) async fn tick(bot: &Bot, configs: &Configs, db: &Db) -> Result<()> {
    for scope in jobs::scopes(configs, db).await? {
        if let Err(err) = send_due(bot, &scope.config, &scope.db).await {
            log::error!(
                "Не удалось разослать напоминания об оплате кабинету {}: {err:#}",
                scope.tutor
            );
        }
    }
    Ok(())
}

async fn send_due(bot: &Bot, config: &Config, db: &Db) -> Result<()> {
    let behavior = config.behavior();
    let Some(&longest) = behavior.payment_reminders.last() else {
        return Ok(());
    };
    // Реквизиты одни на всех: читаем раз за проход.
    let settings = db.payment_settings().await?;
    // Срок оплаты — локальная дата репетитора, поэтому и «сегодня» местное.
    let today = behavior.now().date_naive();
    for payment in db.unpaid_payments_due(today, longest).await? {
        let left_days = (payment.due - today).num_days();
        let Some(due) = due_reminder(&behavior.payment_reminders, left_days, payment.sent_days)
        else {
            continue;
        };
        // Сначала отметка, потом отправка: если база недоступна, лучше не отправить,
        // чем слать одно и то же напоминание каждые 15 минут. false — отметка за
        // срок уже есть (в том числе чужая строка с тем же ключом: доставка могла
        // состояться), поэтому повторно не шлём.
        if !db.mark_payment_reminded(payment.id, due).await? {
            continue;
        }
        let message = reminder_text(
            payment.lessons, payment.amount, payment.due, settings.phone.as_deref(),
        );
        // Получатель — настройка ученика; модель PaymentReminder её не несёт.
        let recipient = db
            .student_by_id(payment.student_id)
            .await?
            .map(|s| s.payment_reminder_recipient)
            .unwrap_or(ReminderRecipient::Student);
        let parents = match recipient {
            ReminderRecipient::Student => Vec::new(),
            _ => db.parents_of_student(payment.student_id).await?,
        };
        // (user_id, родитель?): ученик первым, затем родители; «родитель» без
        // привязанных активных родителей — обратно ученику.
        let mut targets: Vec<(i64, bool)> = Vec::new();
        match recipient {
            ReminderRecipient::Student => targets.push((payment.user_id, false)),
            ReminderRecipient::Both => {
                targets.push((payment.user_id, false));
                targets.extend(parents.iter().map(|&id| (id, true)));
            }
            ReminderRecipient::Parent if parents.is_empty() => {
                targets.push((payment.user_id, false));
            }
            ReminderRecipient::Parent => {
                targets.extend(parents.iter().map(|&id| (id, true)));
            }
        }
        for (user_id, is_parent) in targets {
            let keyboard = reminder_button(config, payment.student_id, is_parent);
            // Без Telegram (user_id < 0) notify молча пропускает.
            if let Some(name) = &settings.qr_path {
                notify::send_photo_with(
                    bot, &config.uploads_dir, user_id, name, message.clone(), keyboard,
                ).await;
            } else if let Some(keyboard) = keyboard {
                notify::send_with(bot, user_id, message.clone(), keyboard).await;
            } else {
                notify::send(bot, user_id, message.clone()).await;
            }
        }
    }
    Ok(())
}

/// Какое напоминание отправить, если до срока осталось `left_days` дней: самое
/// близкое к сроку из `days` (дни по возрастанию), в чьё окно счёт уже попал.
/// `None`, если счёт ещё не попал ни в одно окно или это напоминание (или более
/// близкое) уже ушло. Просроченные счета (`left_days < 0`) попадают в самое
/// маленькое окно.
fn due_reminder(days: &[u64], left_days: i64, sent_days: Option<i64>) -> Option<u64> {
    // Значение вне i64 заведомо больше любого оставшегося срока: такое окно не
    // срабатывает, а не превращается в отрицательное сравнение.
    let due = *days
        .iter()
        .find(|&&d| i64::try_from(d).is_ok_and(|d| left_days <= d))?;
    let due_i64 = i64::try_from(due).ok()?;
    match sent_days {
        Some(sent) if sent <= due_i64 => None,
        _ => Some(due),
    }
}

/// Текст напоминания: «Пора оплатить: 4 занятия, 6000 ₽, до 3.11»; с телефоном
/// реквизитов — второй строкой «Телефон для перевода: …».
///
/// Срок оплаты — календарная дата, о которой договорились с репетитором, а не
/// момент времени: `<tg-time>` показал бы читателю другой день, поэтому дату
/// намеренно не оборачиваем в тег.
fn reminder_text(lessons: i64, amount: i64, due: NaiveDate, phone: Option<&str>) -> String {
    let mut text = format!(
        "Пора оплатить: {}, {} ₽, до {}",
        text::count(lessons as usize, ["занятие", "занятия", "занятий"]),
        amount,
        text::date(due),
    );
    if let Some(phone) = phone {
        text.push_str(&format!("\nТелефон для перевода: {phone}"));
    }
    text
}

/// Кнопка «🧾 Открыть оплаты» с глубокой ссылкой в веб-приложение: ученику —
/// баннер «Мои оплаты» (`#/my`), родителю — вкладка «Оплаты» карточки ребёнка
/// (`#/children/{id}?tab=payments`). Без WEBAPP_URL кнопки нет.
fn reminder_button(config: &Config, student_id: i64, parent: bool) -> Option<InlineKeyboardMarkup> {
    let base = config.webapp_url.as_ref()?;
    let base = base.as_str().trim_end_matches('/');
    let link = if parent {
        format!("{base}#/children/{student_id}?tab=payments")
    } else {
        format!("{base}#/my")
    };
    let url = url::Url::parse(&link).ok()?;
    Some(InlineKeyboardMarkup::new([vec![
        InlineKeyboardButton::web_app("🧾 Открыть оплаты", WebAppInfo { url }),
    ]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::db::PaymentPatch;
    use crate::db::StudentPaymentPatch;
    use crate::models::{PaymentReminder, Student, User};
    use crate::storage;
    use crate::web::testing;
    use chrono::{SubsecRound, TimeDelta, Utc};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    const DAYS: [u64; 2] = [1, 3];

    fn due(left_days: i64, sent_days: Option<i64>) -> Option<u64> {
        due_reminder(&DAYS, left_days, sent_days)
    }

    #[test]
    fn each_window_fires_once() {
        // Дальше трёх дней: рано. Пустой список — напоминаний нет.
        assert_eq!(due(4, None), None);
        assert_eq!(due_reminder(&[], 0, None), None);
        // Три дня: окно «за 3», потом до окна «за 1» тишина.
        assert_eq!(due(3, None), Some(3));
        assert_eq!(due(2, Some(3)), None);
        // Один день: окно «за 1», потом тишина, включая день в день и просрочку.
        assert_eq!(due(1, Some(3)), Some(1));
        assert_eq!(due(0, Some(1)), None);
        assert_eq!(due(-5, Some(1)), None);
    }

    #[test]
    fn extreme_window_does_not_panic() {
        assert_eq!(due_reminder(&[u64::MAX], 0, None), None);
        assert_eq!(due_reminder(&[1, u64::MAX], 2, None), None);
    }

    #[tokio::test]
    async fn extreme_max_days_is_an_error_not_a_panic() {
        let (db, path) = open("extreme-days").await;
        let today = Utc::now().date_naive();

        assert!(db.unpaid_payments_due(today, u64::MAX).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn missed_and_overdue_collapse_to_the_closest_window() {
        // Счёт создали внутри окна или бот лежал: только ближайшее окно.
        assert_eq!(due(2, None), Some(3));
        assert_eq!(due(0, None), Some(1));
        // Просроченный счёт: самое маленькое окно, один раз.
        assert_eq!(due(-10, None), Some(1));
        // Ушло «за 3», счёт просрочен: «за 1» ещё не уходило — отправится.
        assert_eq!(due(-10, Some(3)), Some(1));
    }

    #[test]
    fn text_template() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 3).unwrap();
        assert_eq!(reminder_text(4, 6000, day, None), "Пора оплатить: 4 занятия, 6000 ₽, до 3.11");
        assert_eq!(reminder_text(1, 1500, day, None), "Пора оплатить: 1 занятие, 1500 ₽, до 3.11");
        assert_eq!(reminder_text(5, 0, day, None), "Пора оплатить: 5 занятий, 0 ₽, до 3.11");
        assert_eq!(reminder_text(11, 100, day, None), "Пора оплатить: 11 занятий, 100 ₽, до 3.11");
        // Телефон реквизитов — второй строкой.
        assert_eq!(
            reminder_text(4, 6000, day, Some("+7 900 123-45-67")),
            "Пора оплатить: 4 занятия, 6000 ₽, до 3.11\nТелефон для перевода: +7 900 123-45-67"
        );
    }

    async fn pupil(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User { id: user_id, username: None, name: name.to_string() })
            .await
            .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-payremind-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        (db, path)
    }

    #[test]
    fn reminder_button_links() {
        let config = testing::config(); // webapp_url https://app.example.ru
        let link_of = |parent: bool| {
            let kb = reminder_button(&config, 7, parent).unwrap();
            let json = serde_json::to_value(&kb).unwrap();
            assert_eq!(json["inline_keyboard"][0][0]["text"], "🧾 Открыть оплаты");
            json["inline_keyboard"][0][0]["web_app"]["url"].as_str().unwrap().to_string()
        };
        // url::Url всегда вставляет корневой «/» перед «#» (как в receipt_button).
        assert_eq!(link_of(false), "https://app.example.ru/#/my");
        assert_eq!(link_of(true), "https://app.example.ru/#/children/7?tab=payments");
        // Хвостовой слэш базы обрезан, двойного «/#» нет.
        let slash = Config {
            webapp_url: Some(url::Url::parse("https://app.example.ru/").unwrap()),
            ..testing::config()
        };
        let kb = reminder_button(&slash, 7, false).unwrap();
        assert_eq!(
            serde_json::to_value(&kb).unwrap()["inline_keyboard"][0][0]["web_app"]["url"],
            "https://app.example.ru/#/my"
        );
        // Без WEBAPP_URL кнопки нет.
        let none = Config { webapp_url: None, ..testing::config() };
        assert!(reminder_button(&none, 7, false).is_none());
        assert!(reminder_button(&none, 7, true).is_none());
    }

    fn sent_days(rows: &[PaymentReminder], id: i64) -> Option<i64> {
        rows.iter().find(|r| r.id == id).unwrap().sent_days
    }

    #[tokio::test]
    async fn send_due_marks_once_and_stops_on_payment() {
        // Бот недоступен: отправка не удаётся, но отметка ставится ДО неё,
        // поэтому повторный проход ничего не отмечает заново.
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        // Пояс testing::config() — UTC, поэтому «сегодня» совпадает с UTC-датой.
        let config = testing::config().with_behavior(|b| b.payment_reminders = vec![1, 3]);
        let path = std::env::temp_dir()
            .join(format!("bot-test-payremind-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let web = pupil(&db, -1, "Веб").await;
        let today = Utc::now().date_naive();
        let now = Utc::now().trunc_subsecs(0);

        let overdue = db.add_payment(
            ivan.id, None, None, 1, 1000, today - TimeDelta::days(5), now,
        ).await.unwrap();
        let soon = db.add_payment(
            ivan.id, None, None, 2, 2000, today + TimeDelta::days(2), now,
        ).await.unwrap();
        // Далёкий счёт в окно не попадает; оплаченный не напоминает.
        let far = db.add_payment(
            ivan.id, None, None, 3, 3000, today + TimeDelta::days(10), now,
        ).await.unwrap();
        let paid = db.add_payment(
            ivan.id, None, None, 1, 500, today + TimeDelta::days(1), now,
        ).await.unwrap();
        db.update_payment(
            paid.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now,
        ).await.unwrap();
        // Ученик без Telegram: отметка ставится, отправка молча пропускается.
        let web_payment = db.add_payment(
            web.id, None, None, 1, 700, today + TimeDelta::days(1), now,
        ).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(sent_days(&rows, overdue.id), Some(1));
        assert_eq!(sent_days(&rows, soon.id), Some(3));
        assert_eq!(sent_days(&rows, web_payment.id), Some(1));
        assert!(rows.iter().all(|r| r.id != far.id && r.id != paid.id));

        // Повторный проход (перезапуск): новых отметок нет.
        send_due(&bot, &config, &db).await.unwrap();
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(sent_days(&rows, overdue.id), Some(1));
        assert_eq!(sent_days(&rows, soon.id), Some(3));
        assert_eq!(sent_days(&rows, web_payment.id), Some(1));

        // Оплата останавливает напоминания: счёт выпадает из выборки.
        db.update_payment(
            soon.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now,
        ).await.unwrap();
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert!(rows.iter().all(|r| r.id != soon.id));
        // Оплаченный счёт не отмечался: снятие оплаты показывает чистую историю.
        db.update_payment(
            paid.id, &PaymentPatch { paid: Some(false), ..Default::default() }, now,
        ).await.unwrap();
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(sent_days(&rows, paid.id), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn recipient_settings_route_the_reminder() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let uploads = std::env::temp_dir()
            .join(format!("bot-test-payremind-qr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&uploads);
        let config = Config { uploads_dir: uploads.clone(), ..testing::config() }
            .with_behavior(|b| b.payment_reminders = vec![1, 3]);
        let (db, path) = open("recipients").await;
        // Реквизиты: QR на диске + телефон.
        let stored = storage::save(&config.uploads_dir, b"qr-image-bytes").await.unwrap();
        db.set_payment_qr(&stored.name, "qr.png", "image/png", stored.size as i64).await.unwrap();
        const PHONE: &str = "+7 900 123-45-67";
        db.set_payment_phone(Some(PHONE)).await.unwrap();

        let ivan = pupil(&db, 10, "Иван").await;   // Student (default), родитель привязан — игнор
        let maria = pupil(&db, 20, "Мария").await;  // Both
        let petya = pupil(&db, 30, "Петя").await;   // Parent, родитель привязан
        let sasha = pupil(&db, 40, "Саша").await;   // Parent, родителей нет — fallback ученику
        let web = pupil(&db, -1, "Веб").await;      // Both, без Telegram — пропуск, родитель получает
        let olga = testing::parent(&db, 55, "Ольга").await;
        let petr = testing::parent(&db, 66, "Пётр").await;
        db.link_child(olga.id, ivan.id).await.unwrap();
        db.link_child(olga.id, maria.id).await.unwrap();
        db.link_child(olga.id, web.id).await.unwrap();
        db.link_child(petr.id, petya.id).await.unwrap();
        for (id, r) in [
            (maria.id, ReminderRecipient::Both),
            (petya.id, ReminderRecipient::Parent),
            (sasha.id, ReminderRecipient::Parent),
            (web.id, ReminderRecipient::Both),
        ] {
            db.update_student_payment_settings(
                id, &StudentPaymentPatch { recipient: Some(r), ..Default::default() },
            ).await.unwrap();
        }

        let today = Utc::now().date_naive(); // пояс testing::config() — UTC
        let now = Utc::now().trunc_subsecs(0);
        let due_day = today + TimeDelta::days(1); // окно «за 1»
        // ORDER BY p.due, p.id: одинаковый срок → порядок создания.
        let p_ivan = db.add_payment(ivan.id, None, None, 1, 1000, due_day, now).await.unwrap();
        let p_maria = db.add_payment(maria.id, None, None, 2, 2000, due_day, now).await.unwrap();
        let p_petya = db.add_payment(petya.id, None, None, 3, 3000, due_day, now).await.unwrap();
        let p_sasha = db.add_payment(sasha.id, None, None, 4, 4000, due_day, now).await.unwrap();
        let p_web = db.add_payment(web.id, None, None, 5, 5000, due_day, now).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![
                (10, reminder_text(1, 1000, due_day, Some(PHONE))),
                (20, reminder_text(2, 2000, due_day, Some(PHONE))),
                (55, reminder_text(2, 2000, due_day, Some(PHONE))), // Ольга — родитель Марии
                (66, reminder_text(3, 3000, due_day, Some(PHONE))), // Пётр — родитель Пети
                (40, reminder_text(4, 4000, due_day, Some(PHONE))), // Саша — fallback
                (55, reminder_text(5, 5000, due_day, Some(PHONE))), // Ольга — родитель веб-ученика
            ]
        );
        let entries = log.lock().unwrap().clone();
        // Все сообщения — фото с QR; кнопка одна, подпись единая, ссылка по получателю.
        for entry in &entries {
            assert_eq!(entry["photo"].as_str().unwrap(), stored.name);
            let kb = &entry["reply_markup"]["inline_keyboard"];
            assert_eq!(kb.as_array().unwrap().len(), 1);
            assert_eq!(kb[0][0]["text"], "🧾 Открыть оплаты");
        }
        let url_of = |entry: &Value| {
            entry["reply_markup"]["inline_keyboard"][0][0]["web_app"]["url"]
                .as_str().unwrap().to_string()
        };
        assert_eq!(url_of(&entries[0]), "https://app.example.ru/#/my"); // Иван
        assert_eq!(url_of(&entries[1]), "https://app.example.ru/#/my"); // Мария
        assert_eq!(url_of(&entries[2]),
            format!("https://app.example.ru/#/children/{}?tab=payments", maria.id)); // Ольга
        assert_eq!(url_of(&entries[3]),
            format!("https://app.example.ru/#/children/{}?tab=payments", petya.id)); // Пётр
        assert_eq!(url_of(&entries[4]), "https://app.example.ru/#/my"); // Саша (fallback)
        assert_eq!(url_of(&entries[5]),
            format!("https://app.example.ru/#/children/{}?tab=payments", web.id)); // Ольга
        // Отметки «за 1» у всех пяти счетов (хелпер sent_days уже есть в тест-модуле).
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(sent_days(&rows, p_ivan.id), Some(1));
        assert_eq!(sent_days(&rows, p_maria.id), Some(1));
        assert_eq!(sent_days(&rows, p_petya.id), Some(1));
        assert_eq!(sent_days(&rows, p_sasha.id), Some(1));
        assert_eq!(sent_days(&rows, p_web.id), Some(1));
        // Повторный проход (перезапуск): новых сообщений нет.
        let before = testing::sent(&log);
        send_due(&bot, &config, &db).await.unwrap();
        assert_eq!(testing::sent(&log), before);

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&uploads);
    }

    #[tokio::test]
    async fn no_qr_sends_text() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config().with_behavior(|b| b.payment_reminders = vec![1, 3]);
        let (db, path) = open("no-qr").await;
        const PHONE: &str = "+7 900 123-45-67";
        db.set_payment_phone(Some(PHONE)).await.unwrap(); // QR НЕ сохраняем
        let ivan = pupil(&db, 10, "Иван").await;
        let maria = pupil(&db, 20, "Мария").await;
        let today = Utc::now().date_naive();
        let now = Utc::now().trunc_subsecs(0);
        let due_day = today + TimeDelta::days(1);
        db.add_payment(ivan.id, None, None, 2, 2000, due_day, now).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        // Без QR — текст (не фото), с телефоном и кнопкой ученику.
        assert_eq!(
            testing::sent(&log),
            vec![(10, reminder_text(2, 2000, due_day, Some(PHONE)))]
        );
        {
            let entries = log.lock().unwrap();
            assert!(entries[0].get("photo").is_none());
            assert_eq!(
                entries[0]["reply_markup"]["inline_keyboard"][0][0]["web_app"]["url"],
                "https://app.example.ru/#/my"
            );
        }

        // Стираем телефон и выключаем webapp: второй счёт уходит plain-текстом без кнопки.
        db.set_payment_phone(None).await.unwrap();
        let config2 = Config { webapp_url: None, ..testing::config() }
            .with_behavior(|b| b.payment_reminders = vec![1, 3]);
        db.add_payment(maria.id, None, None, 1, 1500, due_day, now).await.unwrap();
        send_due(&bot, &config2, &db).await.unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![
                (10, reminder_text(2, 2000, due_day, Some(PHONE))),
                (20, reminder_text(1, 1500, due_day, None)),
            ]
        );
        let entries = log.lock().unwrap();
        assert!(entries[1].get("photo").is_none());
        assert!(entries[1].get("reply_markup").is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn no_webapp_url_sends_photo_without_button() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let uploads = std::env::temp_dir()
            .join(format!("bot-test-payremind-qr-nowebapp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&uploads);
        let config = Config { webapp_url: None, uploads_dir: uploads.clone(), ..testing::config() }
            .with_behavior(|b| b.payment_reminders = vec![1, 3]);
        let (db, path) = open("no-webapp").await;
        let stored = storage::save(&config.uploads_dir, b"qr-image-bytes").await.unwrap();
        db.set_payment_qr(&stored.name, "qr.png", "image/png", stored.size as i64).await.unwrap();
        // Телефон НЕ задаём.
        let ivan = pupil(&db, 10, "Иван").await;
        let today = Utc::now().date_naive();
        let now = Utc::now().trunc_subsecs(0);
        let due_day = today + TimeDelta::days(1);
        db.add_payment(ivan.id, None, None, 1, 1000, due_day, now).await.unwrap();

        send_due(&bot, &config, &db).await.unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![(10, reminder_text(1, 1000, due_day, None))]
        );
        let entries = log.lock().unwrap();
        assert_eq!(entries[0]["photo"].as_str().unwrap(), stored.name); // фото есть
        assert!(entries[0].get("reply_markup").is_none());              // кнопки нет

        drop(db);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&uploads);
    }

    #[tokio::test]
    async fn tick_marks_once_for_the_only_tutor() {
        // Бот недоступен: отметка ставится до отправки, поэтому повторный тик
        // ничего не меняет. Сроки напоминаний есть только в сохранённой строке
        // кабинета; в конфиге `main` списки пусты, поэтому отметку может
        // поставить только `scope.config`.
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("tick-pay").await;
        db.bootstrap_owner(1).await.unwrap();
        // Строка настроек как в бою: env задаёт все три списка, пустая колонка
        // списка не читается обратно (`BehaviorSettings::from_row` — ошибка).
        db.ensure_app_settings(
            &BehaviorSettings {
                reminders: vec![5, 30],
                payment_reminders: vec![1, 3],
                homework_reminders: vec![3, 24],
                ..BehaviorSettings::test_default()
            }
            .to_row(),
        )
        .await
        .unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let today = Utc::now().date_naive();
        let now = Utc::now().trunc_subsecs(0);
        // Просроченный счёт: самое маленькое окно, один раз.
        let payment = db
            .add_payment(ivan.id, None, None, 1, 1000, today - TimeDelta::days(5), now)
            .await
            .unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(sent_days(&rows, payment.id), Some(1));

        // Повторный проход (перезапуск): новых отметок нет.
        tick(&bot, &configs, &db).await.unwrap();
        let rows = db.unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(sent_days(&rows, payment.id), Some(1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn send_due_skips_preexisting_foreign_mark() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config().with_behavior(|b| b.payment_reminders = vec![1]);
        let (db, path) = open("foreign-mark").await;
        // `seed_tutor` живёт в тестах `src/db.rs`: здесь та же строка руками.
        db.exec_test_sql(
            "INSERT INTO users (id, name) VALUES
                 (1, 'П'), (2, 'В'), (10, 'Иван'), (11, 'Мария');
             INSERT INTO tutors (id, name, created_at) VALUES
                 (1, 'П', '2026-11-01T00:00:00Z'),
                 (2, 'В', '2026-11-01T00:00:00Z')",
        )
        .await
        .unwrap();
        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let control = db.scoped(1).add_student(11, "Мария", None).await.unwrap();
        let today = Utc::now().date_naive();
        let now = Utc::now().trunc_subsecs(0);
        let due = today + TimeDelta::days(1);
        let blocked = db
            .scoped(1)
            .add_payment(own.id, None, None, 1, 1000, due, now)
            .await
            .unwrap();
        let sent = db
            .scoped(1)
            .add_payment(control.id, None, None, 1, 1000, due, now)
            .await
            .unwrap();
        // Глобальный ключ первого счёта занят отметкой другого владельца:
        // доставка могла уже состояться, поэтому повторно не шлём.
        db.exec_test_sql(&format!(
            "INSERT INTO payment_reminders_sent (payment_id, days_before, owner_id)
             VALUES ({}, 1, 2)",
            blocked.id
        ))
        .await
        .unwrap();

        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        // Счёт с чужой отметкой пропущен; уходит только контрольный счёт.
        let messages = testing::sent(&log);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(
            messages.iter().any(|(user, text)| {
                *user == control.user_id && text.contains("Пора оплатить")
            }),
            "{messages:?}"
        );
        assert!(
            !messages.iter().any(|(user, _)| *user == own.user_id),
            "{messages:?}"
        );
        // Чужая отметка остаётся как была: вызов ничего не переписывает.
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT owner_id FROM payment_reminders_sent
                 WHERE payment_id = {} AND days_before = 1",
                blocked.id
            ))
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM payment_reminders_sent WHERE payment_id = {}",
                blocked.id
            ))
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM payment_reminders_sent
                 WHERE payment_id = {} AND owner_id = 1",
                sent.id
            ))
            .await
            .unwrap(),
            1
        );

        // Повторный проход ничего не отправляет: отметки держат оба счёта.
        log.lock().unwrap().clear();
        send_due(&bot, &config, &db.scoped(1)).await.unwrap();
        assert!(testing::sent(&log).is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn two_tutors_get_their_own_payment_reminders() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("two-tutors-payremind").await;
        testing::two_tutors(&db, 1, 2).await;
        db.scoped(1).set_payment_phone(Some("+7 111")).await.unwrap();
        db.scoped(2).set_payment_phone(Some("+7 222")).await.unwrap();
        let today = Utc::now().date_naive();
        let now = Utc::now().trunc_subsecs(0);
        let ivan = pupil(&db.scoped(1), 10, "Иван").await;
        let maria = pupil(&db.scoped(2), 20, "Мария").await;
        db.scoped(1)
            .add_payment(ivan.id, None, None, 2, 3000, today + TimeDelta::days(1), now)
            .await
            .unwrap();
        db.scoped(2)
            .add_payment(maria.id, None, None, 2, 3000, today + TimeDelta::days(1), now)
            .await
            .unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        let sent = testing::sent(&log);
        assert_eq!(
            sent.iter().map(|(chat, _)| *chat).collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert!(sent[0].1.contains("+7 111"));
        assert!(!sent[0].1.contains("+7 222"));
        assert!(sent[1].1.contains("+7 222"));
        assert!(!sent[1].1.contains("+7 111"));

        // Повторный проход: оба счёта отмечены своим кабинетом.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 2);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
