//! Напоминания ученику об оплате счёта: за сроки из `PAYMENT_REMINDER_DAYS`.
//!
//! Раз в 15 минут бот смотрит неоплаченные счета активных учеников и отправляет
//! самое близкое к сроку напоминание, которое ещё не уходило. Что отправлено,
//! хранится в базе, поэтому после перезапуска напоминания не дублируются,
//! а пропущенные за время простоя сводятся к одному, самому свежему.

use crate::config::Config;
use crate::db::Db;
use crate::{notify, text};
use anyhow::Result;
use chrono::NaiveDate;
use std::{sync::Arc, time::Duration};
use teloxide::prelude::*;
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);

/// Фоновая задача, работает, пока работает бот.
pub async fn run(bot: Bot, config: Arc<Config>, db: Db) {
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(err) = send_due(&bot, &config, &db).await {
            log::error!("Не удалось разослать напоминания об оплате: {err:#}");
        }
    }
}

async fn send_due(bot: &Bot, config: &Config, db: &Db) -> Result<()> {
    let Some(&longest) = config.payment_reminders.last() else {
        return Ok(());
    };
    // Срок оплаты — локальная дата репетитора, поэтому и «сегодня» местное.
    let today = config.now().date_naive();
    for payment in db.unpaid_payments_due(today, longest).await? {
        let left_days = (payment.due - today).num_days();
        let Some(due) = due_reminder(&config.payment_reminders, left_days, payment.sent_days)
        else {
            continue;
        };
        // Сначала отметка, потом отправка: если база недоступна, лучше не отправить,
        // чем слать одно и то же напоминание каждые 15 минут.
        db.mark_payment_reminded(payment.id, due).await?;
        let message = reminder_text(payment.lessons, payment.amount, payment.due);
        // Только ученику; без Telegram (user_id < 0) notify::send молча пропускает.
        notify::send(bot, payment.user_id, message).await;
    }
    Ok(())
}

/// Какое напоминание отправить, если до срока осталось `left_days` дней: самое
/// близкое к сроку из `days` (дни по возрастанию), в чьё окно счёт уже попал.
/// `None`, если счёт ещё не попал ни в одно окно или это напоминание (или более
/// близкое) уже ушло. Просроченные счета (`left_days < 0`) попадают в самое
/// маленькое окно.
fn due_reminder(days: &[u64], left_days: i64, sent_days: Option<i64>) -> Option<u64> {
    let due = *days.iter().find(|&&d| left_days <= d as i64)?;
    match sent_days {
        Some(sent) if sent <= due as i64 => None,
        _ => Some(due),
    }
}

/// Текст напоминания: «Пора оплатить: 4 занятия, 6000 ₽, до 3.11».
fn reminder_text(lessons: i64, amount: i64, due: NaiveDate) -> String {
    format!(
        "Пора оплатить: {}, {} ₽, до {}",
        text::count(lessons as usize, ["занятие", "занятия", "занятий"]),
        amount,
        text::date(due),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::PaymentPatch;
    use crate::models::{PaymentReminder, Student, User};
    use crate::web::testing;
    use chrono::{SubsecRound, TimeDelta, Utc};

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
        assert_eq!(reminder_text(4, 6000, day), "Пора оплатить: 4 занятия, 6000 ₽, до 3.11");
        assert_eq!(reminder_text(1, 1500, day), "Пора оплатить: 1 занятие, 1500 ₽, до 3.11");
        assert_eq!(reminder_text(5, 0, day), "Пора оплатить: 5 занятий, 0 ₽, до 3.11");
        assert_eq!(reminder_text(11, 100, day), "Пора оплатить: 11 занятий, 100 ₽, до 3.11");
    }

    async fn pupil(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User { id: user_id, username: None, name: name.to_string() })
            .await
            .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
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
        let config = Config { payment_reminders: vec![1, 3], ..testing::config() };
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
}