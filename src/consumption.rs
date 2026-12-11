//! Автосписание занятий и очередь пропусков без предупреждения (мягкое списание).
//!
//! Раз в 15 минут бот смотрит прошедшие активные уроки с отметкой посещаемости,
//! у которых ещё нет строки журнала: «был» списывает занятие из старейшего
//! оплаченного пакета с остатком (FIFO), пропуск без предупреждения ставит
//! в очередь «списать или простить» и один раз уведомляет репетитора.
//! Предупреждённый пропуск остаётся на балансе пакета, поурочная оплата
//! посещаемостью не списывается, отменённые уроки не списываются никогда.
//! Строка журнала уникальна на пару (урок, ученик), поэтому после перезапуска
//! списания и уведомления не дублируются; если оплаченного счёта пока нет,
//! кандидат просто ждёт следующего тика.

use crate::config::{Config, Configs};
use crate::db::Db;
use crate::jobs;
use crate::models::{Attendance, ConsumptionCandidate, ConsumptionReason};
use crate::service::now_utc;
use crate::{notify, text};
use anyhow::Result;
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
            log::error!("Не удалось обработать списания занятий: {err:#}");
        }
    }
}

/// Один проход по кабинетам. Ошибка кабинета логируется и не мешает другим;
/// ошибка списка кабинетов общая для тика.
pub(crate) async fn tick(bot: &Bot, configs: &Configs, db: &Db) -> Result<()> {
    for scope in jobs::scopes(configs, db).await? {
        if let Err(err) = consume_due(bot, &scope.config, &scope.db).await {
            log::error!("Не удалось обработать списания кабинету {}: {err:#}", scope.tutor);
        }
    }
    Ok(())
}

async fn consume_due(bot: &Bot, config: &Config, db: &Db) -> Result<()> {
    let now = now_utc(config);
    // Скан сам отсеивает отменённые уроки, per_lesson-учеников и пары со строкой
    // журнала; группы раскрыты по активным участникам. Ошибка базы прерывает тик:
    // она логируется в run, необработанные кандидаты придут снова через 15 минут.
    for candidate in db.consumption_candidates(now).await? {
        match candidate.attendance {
            Attendance::Attended => {
                // FIFO: старейший оплаченный счёт с остатком. Нет такого счёта —
                // ждём следующего тика: кандидат останется в выборке, строки нет.
                let Some(payment) = db.fifo_payment(candidate.student_id).await? else {
                    continue;
                };
                db.insert_consumption(
                    payment.id,
                    Some(candidate.lesson_id),
                    candidate.student_id,
                    -1,
                    ConsumptionReason::Attended,
                    now,
                )
                .await?;
                // false — пара уже списана (например, вручную): пропускаем молча.
                // Уведомлений про attended репетитору нет.
            }
            Attendance::Absent if candidate.warned => {
                // Предупреждённый пропуск остаётся на балансе пакета (решение 6):
                // строки нет, кандидат будет возвращаться сканом — так и задумано.
                continue;
            }
            Attendance::Absent => {
                // Мягкое списание: очередь pending/0. payment_id NOT NULL, поэтому
                // берём текущий счёт как временную ссылку: «списать» заново выберет
                // FIFO на момент решения, «простить» сохранит ссылку в истории.
                // Счетов нет вовсе — ждём следующего тика, строки нет.
                let Some(payment) = db.current_payment(candidate.student_id).await? else {
                    continue;
                };
                let created = db
                    .insert_consumption(
                        payment.id,
                        Some(candidate.lesson_id),
                        candidate.student_id,
                        0,
                        ConsumptionReason::Pending,
                        now,
                    )
                    .await?;
                // Уведомление ровно одно на созданную строку: повторный тик пару
                // уже не увидит (NOT EXISTS), а гонка даёт false — без сообщения.
                if created {
                    let message = burn_text(config, &candidate);
                    match burn_button(config, candidate.student_id) {
                        Some(keyboard) => {
                            notify::send_with(bot, config.id, message, keyboard).await;
                        }
                        None => {
                            notify::send(bot, config.id, message).await;
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// Текст уведомления репетитору о пропуске без предупреждения. У группового
/// урока заголовок «👥 группа» включается, у разового заголовок — имя ученика
/// (повторять его не нужно), образец — service::lessons::cant_come.
fn burn_text(config: &Config, candidate: &ConsumptionCandidate) -> String {
    let moment = text::moment(config.local(candidate.starts_at));
    if candidate.lesson_title.starts_with("👥 ") {
        format!(
            "⚠️ {} пропустил урок {} без предупреждения: {moment}. Списать занятие или простить?",
            candidate.student_name, candidate.lesson_title
        )
    } else {
        format!(
            "⚠️ {} пропустил урок без предупреждения: {moment}. Списать занятие или простить?",
            candidate.student_name
        )
    }
}

/// Кнопка «🧾 Открыть оплаты» с глубокой ссылкой на оплаты ученика; без
/// WEBAPP_URL кнопки нет. Локальная копия приватной service::payments::receipt_button.
fn burn_button(config: &Config, student_id: i64) -> Option<InlineKeyboardMarkup> {
    let base = config.webapp_url.as_ref()?;
    let link = format!(
        "{}#/students/{student_id}/payments",
        base.as_str().trim_end_matches('/')
    );
    let url = url::Url::parse(&link).ok()?;
    Some(InlineKeyboardMarkup::new([vec![
        InlineKeyboardButton::web_app("🧾 Открыть оплаты", WebAppInfo { url }),
    ]]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Booking, PaymentPatch, StudentPaymentPatch, UtcInterval};
    use crate::models::{Payment, PaymentMode, Student, User, Who};
    use crate::web::testing;
    use chrono::{DateTime, SubsecRound, TimeDelta, TimeZone, Utc};
    use std::sync::Mutex;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-consume-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        (db, path)
    }

    async fn pupil(db: &Db, user_id: i64, name: &str) -> Student {
        db.upsert_user(&User { id: user_id, username: None, name: name.to_string() })
            .await
            .unwrap();
        db.add_student(user_id, name, None).await.unwrap()
    }

    /// Урок со стартом через `start_h` часов от `now` (отрицательный — прошедший);
    /// интервалы не пересекаются. Образец homework_reminders::tests::lesson.
    async fn lesson(db: &Db, who: Who, now: DateTime<Utc>, start_h: i64) -> i64 {
        let start = now + TimeDelta::hours(start_h);
        let Booking::Added(lessons) = db
            .add_lessons(who, &[UtcInterval::new(start, start + TimeDelta::hours(1))])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        lessons[0].id
    }

    /// Оплаченный пакетный счёт: paid_at = `at` (порядок FIFO задаётся им).
    async fn paid(db: &Db, student_id: i64, lessons: i64, at: DateTime<Utc>) -> Payment {
        let p = db
            .add_payment(student_id, None, None, lessons, lessons * 1500, at.date_naive(), at)
            .await
            .unwrap();
        db.update_payment(p.id, &PaymentPatch { paid: Some(true), ..Default::default() }, at)
            .await
            .unwrap()
            .unwrap()
    }

    #[test]
    fn burn_text_templates() {
        let config = testing::config(); // пояс UTC
        let starts_at = Utc.with_ymd_and_hms(2026, 11, 3, 10, 0, 0).unwrap();
        let mut candidate = ConsumptionCandidate {
            lesson_id: 1,
            student_id: 7,
            student_name: "Иван".to_string(),
            lesson_title: "Иван".to_string(),
            starts_at,
            attendance: Attendance::Absent,
            warned: false,
        };
        assert_eq!(
            burn_text(&config, &candidate),
            "⚠️ Иван пропустил урок без предупреждения: вторник, 3.11 в 10:00. Списать занятие или простить?"
        );
        candidate.lesson_title = "👥 Python".to_string();
        assert_eq!(
            burn_text(&config, &candidate),
            "⚠️ Иван пропустил урок 👥 Python без предупреждения: вторник, 3.11 в 10:00. Списать занятие или простить?"
        );
    }

    #[test]
    fn burn_button_links() {
        let config = testing::config(); // webapp_url https://app.example.ru
        let kb = burn_button(&config, 7).unwrap();
        let json = serde_json::to_value(&kb).unwrap();
        assert_eq!(json["inline_keyboard"][0][0]["text"], "🧾 Открыть оплаты");
        // url::Url всегда вставляет корневой «/» перед «#».
        assert_eq!(
            json["inline_keyboard"][0][0]["web_app"]["url"],
            "https://app.example.ru/#/students/7/payments"
        );
        // Хвостовой слэш базы обрезан, двойного «/#» нет.
        let slash = Config {
            webapp_url: Some(url::Url::parse("https://app.example.ru/").unwrap()),
            ..testing::config()
        };
        let kb = burn_button(&slash, 7).unwrap();
        assert_eq!(
            serde_json::to_value(&kb).unwrap()["inline_keyboard"][0][0]["web_app"]["url"],
            "https://app.example.ru/#/students/7/payments"
        );
        // Без WEBAPP_URL кнопки нет.
        let none = Config { webapp_url: None, ..testing::config() };
        assert!(burn_button(&none, 7).is_none());
    }

    #[tokio::test]
    async fn attended_consumes_fifo_and_waits_without_balance() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config();
        let (db, path) = open("attended-fifo").await;
        let ivan = pupil(&db, 10, "Иван").await;
        let now = Utc::now().trunc_subsecs(0);

        // Два оплаченных счёта: старейший по paid_at на 1 занятие, новый на 2.
        let old = paid(&db, ivan.id, 1, now - TimeDelta::hours(10)).await;
        let fresh = paid(&db, ivan.id, 2, now - TimeDelta::hours(9)).await;
        // Прошедшие отмеченные уроки: l1..l3 съедят оба счёта, l4 останется без баланса.
        let l1 = lesson(&db, Who::Student(ivan.id), now, -6).await;
        let l2 = lesson(&db, Who::Student(ivan.id), now, -4).await;
        let l3 = lesson(&db, Who::Student(ivan.id), now, -2).await;
        let l4 = lesson(&db, Who::Student(ivan.id), now, -1).await;
        for id in [l1, l2, l3, l4] {
            db.set_attendance(id, Some(Attendance::Attended)).await.unwrap();
        }
        // Отменённый (отметка стояла до отмены) и неотмеченный уроки не списываются.
        let cancelled = lesson(&db, Who::Student(ivan.id), now, -8).await;
        db.set_attendance(cancelled, Some(Attendance::Attended)).await.unwrap();
        db.cancel_lesson(cancelled).await.unwrap();
        let unmarked = lesson(&db, Who::Student(ivan.id), now, -10).await;

        consume_due(&bot, &config, &db).await.unwrap();
        // FIFO: l1 — со старейшего счёта, l2 и l3 — с нового; остатки обнулены.
        for (lid, pid) in [(l1, old.id), (l2, fresh.id), (l3, fresh.id)] {
            let row = db.consumption_for_lesson(lid, ivan.id).await.unwrap().unwrap();
            assert_eq!(row.payment_id, pid);
            assert_eq!(row.delta, -1);
            assert_eq!(row.reason, ConsumptionReason::Attended);
        }
        assert_eq!(db.payment_balance(old.id).await.unwrap(), Some(0));
        assert_eq!(db.payment_balance(fresh.id).await.unwrap(), Some(0));
        // Баланса нет: l4 ждёт следующего тика; отменённый и неотмеченный — без строк.
        assert!(db.consumption_for_lesson(l4, ivan.id).await.unwrap().is_none());
        assert!(db.consumption_for_lesson(cancelled, ivan.id).await.unwrap().is_none());
        assert!(db.consumption_for_lesson(unmarked, ivan.id).await.unwrap().is_none());
        // Репетитору про attended ничего не уходит.
        assert!(testing::sent(&log).is_empty());

        // Новый оплаченный счёт: следующий тик списывает l4 (skip+retry).
        let third = paid(&db, ivan.id, 1, now).await;
        consume_due(&bot, &config, &db).await.unwrap();
        let row = db.consumption_for_lesson(l4, ivan.id).await.unwrap().unwrap();
        assert_eq!(row.payment_id, third.id);
        assert_eq!(row.reason, ConsumptionReason::Attended);
        assert!(testing::sent(&log).is_empty());

        // Повторный проход (перезапуск): новых строк нет, выборка пуста.
        let before = db.consumptions_for_student(ivan.id).await.unwrap().len();
        consume_due(&bot, &config, &db).await.unwrap();
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), before);
        assert!(db.consumption_candidates(now_utc(&config)).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn absent_unwarned_queues_pending_and_notifies_once() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config();
        let (db, path) = open("absent-pending").await;
        let ivan = pupil(&db, 10, "Иван").await;
        let maria = pupil(&db, 20, "Мария").await;
        // Мария в группе платит поурочно: автоматика её пропуски не трогает (решение 9).
        db.update_student_payment_settings(
            maria.id,
            &StudentPaymentPatch { group: Some(PaymentMode::PerLesson), ..Default::default() },
        )
        .await
        .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        db.toggle_member(g.id, maria.id).await.unwrap();
        // gl — пропуск без предупреждения; gl2 — Иван предупредил (пропуск навсегда).
        let gl = lesson(&db, Who::Group(g.id), now, -2).await;
        let gl2 = lesson(&db, Who::Group(g.id), now, -4).await;
        db.set_attendance(gl, Some(Attendance::Absent)).await.unwrap();
        db.set_attendance(gl2, Some(Attendance::Absent)).await.unwrap();
        db.add_lesson_warning(gl2, ivan.id, now).await.unwrap();
        // Счета Ивана: оплаченный пакет и более новый неоплаченный. Временный
        // payment_id очереди — текущий счёт (последний неоплаченный), не FIFO.
        let package = paid(&db, ivan.id, 4, now - TimeDelta::hours(5)).await;
        let unpaid = db
            .add_payment(ivan.id, None, None, 2, 3000, now.date_naive(), now)
            .await
            .unwrap();

        consume_due(&bot, &config, &db).await.unwrap();
        // Pending-строка только для Ивана и только gl; delta 0, баланс пакета цел.
        let row = db.consumption_for_lesson(gl, ivan.id).await.unwrap().unwrap();
        assert_eq!(row.payment_id, unpaid.id);
        assert_eq!(row.delta, 0);
        assert_eq!(row.reason, ConsumptionReason::Pending);
        assert!(db.consumption_for_lesson(gl, maria.id).await.unwrap().is_none());
        assert!(db.consumption_for_lesson(gl2, ivan.id).await.unwrap().is_none());
        assert_eq!(db.payment_balance(package.id).await.unwrap(), Some(4));
        let queue = db.pending_consumptions(ivan.id).await.unwrap();
        assert_eq!(queue.len(), 1);
        assert_eq!(queue[0].lesson_id, gl);
        assert_eq!(queue[0].lesson_title, "👥 Python");
        // Репетитору ровно одно сообщение с кнопкой на оплаты ученика.
        let gl_start = now - TimeDelta::hours(2);
        assert_eq!(
            testing::sent(&log),
            vec![(
                testing::TUTOR_ID,
                format!(
                    "⚠️ Иван пропустил урок 👥 Python без предупреждения: {}. Списать занятие или простить?",
                    text::moment(config.local(gl_start))
                ),
            )]
        );
        {
            let entries = log.lock().unwrap();
            let button = &entries[0]["reply_markup"]["inline_keyboard"][0][0];
            assert_eq!(button["text"], "🧾 Открыть оплаты");
            assert_eq!(
                button["web_app"]["url"],
                format!("https://app.example.ru/#/students/{}/payments", ivan.id)
            );
        }

        // Повторный проход (перезапуск): ни новых строк, ни сообщений.
        let before = testing::sent(&log);
        consume_due(&bot, &config, &db).await.unwrap();
        assert_eq!(testing::sent(&log), before);
        assert_eq!(db.pending_consumptions(ivan.id).await.unwrap().len(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn absent_without_invoices_waits_then_queues() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = testing::config();
        let (db, path) = open("absent-no-invoices").await;
        let sasha = pupil(&db, 30, "Саша").await;
        let now = Utc::now().trunc_subsecs(0);
        let l = lesson(&db, Who::Student(sasha.id), now, -2).await;
        db.set_attendance(l, Some(Attendance::Absent)).await.unwrap();

        // Счетов нет вовсе: кандидат ждёт, строки и сообщения нет.
        consume_due(&bot, &config, &db).await.unwrap();
        assert!(db.consumption_for_lesson(l, sasha.id).await.unwrap().is_none());
        assert!(testing::sent(&log).is_empty());
        assert_eq!(db.consumption_candidates(now_utc(&config)).await.unwrap().len(), 1);

        // Неоплаченный счёт появился: следующий тик ставит очередь с ним как временным id.
        let invoice = db
            .add_payment(sasha.id, None, None, 1, 1500, now.date_naive(), now)
            .await
            .unwrap();
        consume_due(&bot, &config, &db).await.unwrap();
        let row = db.consumption_for_lesson(l, sasha.id).await.unwrap().unwrap();
        assert_eq!(row.payment_id, invoice.id);
        assert_eq!(row.reason, ConsumptionReason::Pending);
        assert_eq!(
            testing::sent(&log),
            vec![(
                testing::TUTOR_ID,
                format!(
                    "⚠️ Саша пропустил урок без предупреждения: {}. Списать занятие или простить?",
                    text::moment(config.local(now - TimeDelta::hours(2)))
                ),
            )]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn no_webapp_url_notifies_without_button() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let config = Config { webapp_url: None, ..testing::config() };
        let (db, path) = open("absent-no-webapp").await;
        let ivan = pupil(&db, 10, "Иван").await;
        let now = Utc::now().trunc_subsecs(0);
        let l = lesson(&db, Who::Student(ivan.id), now, -2).await;
        db.set_attendance(l, Some(Attendance::Absent)).await.unwrap();
        paid(&db, ivan.id, 4, now).await;

        consume_due(&bot, &config, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 1);
        let entries = log.lock().unwrap();
        assert_eq!(entries[0]["chat_id"].as_i64(), Some(testing::TUTOR_ID));
        assert!(entries[0].get("reply_markup").is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tick_consumes_for_the_only_tutor() {
        // Единственный кабинет: тик обслуживает его и пишет в его базу.
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("tick-consume").await;
        db.bootstrap_owner(1).await.unwrap();
        let ivan = pupil(&db, 10, "Иван").await;
        let now = Utc::now().trunc_subsecs(0);
        let package = paid(&db, ivan.id, 1, now - TimeDelta::hours(1)).await;
        let l = lesson(&db, Who::Student(ivan.id), now, -2).await;
        db.set_attendance(l, Some(Attendance::Attended)).await.unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        let row = db.consumption_for_lesson(l, ivan.id).await.unwrap().unwrap();
        assert_eq!(row.payment_id, package.id);
        assert_eq!(row.delta, -1);
        assert_eq!(row.reason, ConsumptionReason::Attended);

        // Повторный проход (перезапуск): пары со строкой журнала уже нет в выборке.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn two_tutors_consume_their_own_lessons() {
        let bot = Bot::new(testing::TOKEN)
            .set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("two-tutors-consume").await;
        testing::two_tutors(&db, 1, 2).await;
        let now = Utc::now().trunc_subsecs(0);

        let ivan = pupil(&db.scoped(1), 10, "Иван").await;
        let package1 = paid(&db.scoped(1), ivan.id, 1, now - TimeDelta::hours(1)).await;
        let lesson1 = lesson(&db.scoped(1), Who::Student(ivan.id), now, -2).await;
        db.scoped(1)
            .set_attendance(lesson1, Some(Attendance::Attended))
            .await
            .unwrap();

        let maria = pupil(&db.scoped(2), 20, "Мария").await;
        let package2 = paid(&db.scoped(2), maria.id, 1, now - TimeDelta::hours(1)).await;
        let lesson2 = lesson(&db.scoped(2), Who::Student(maria.id), now, -2).await;
        db.scoped(2)
            .set_attendance(lesson2, Some(Attendance::Attended))
            .await
            .unwrap();

        tick(&bot, &configs, &db).await.unwrap();
        let row = db
            .scoped(1)
            .consumption_for_lesson(lesson1, ivan.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.payment_id, package1.id);
        assert!(db
            .scoped(2)
            .consumption_for_lesson(lesson1, ivan.id)
            .await
            .unwrap()
            .is_none());
        let row = db
            .scoped(2)
            .consumption_for_lesson(lesson2, maria.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.payment_id, package2.id);
        assert!(db
            .scoped(1)
            .consumption_for_lesson(lesson2, maria.id)
            .await
            .unwrap()
            .is_none());

        // Повторный проход: у каждого кабинета ровно одна строка журнала.
        tick(&bot, &configs, &db).await.unwrap();
        assert_eq!(
            db.scoped(1).consumptions_for_student(ivan.id).await.unwrap().len(),
            1
        );
        assert_eq!(
            db.scoped(2).consumptions_for_student(maria.id).await.unwrap().len(),
            1
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
