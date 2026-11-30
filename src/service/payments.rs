//! Оплаты занятий: цена ученика, счета за пакеты, статистика и выбор текущего счёта.
//! Проверки и отказы здесь; экранов, HTTP и Telegram нет.

use super::people::STUDENT_GONE;
use super::{Refusal, now_utc};
use crate::config::Config;
use crate::db::{Db, PaymentPatch};
use crate::models::{Payment, PaymentStats};
use anyhow::Result;
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};

/// Счёта нет. HTTP 404.
pub const PAYMENT_GONE: &str = "Счёта нет в списке";
/// У ученика нет такой серии: чужая или полностью отменённая. HTTP 404.
pub const SERIES_GONE: &str = "У ученика нет такой серии";
/// Цена отрицательная. HTTP 422.
pub const BAD_PRICE: &str = "Цена не может быть отрицательной";
/// Число занятий не больше нуля. HTTP 422.
pub const BAD_LESSONS: &str = "Число занятий должно быть больше нуля";
/// Сумма отрицательная. HTTP 422.
pub const BAD_AMOUNT: &str = "Сумма не может быть отрицательной";
/// Месяц вне 1..=12. HTTP 422.
pub const BAD_MONTH: &str = "Неверный месяц";

/// Серия уроков для формы создания счёта; `first` — местная дата самого раннего
/// активного урока.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Series {
    pub series_id: i64,
    /// Имя ученика или `👥 <группа>`.
    pub title: String,
    /// Число активных уроков серии, прошлых и будущих.
    pub lessons: i64,
    pub first: NaiveDate,
}

/// Цена занятия в целых рублях; `None` стирает цену. Отрицательная цена — отказ.
/// Ученика нет — `STUDENT_GONE`. Неактивного ученика цена тоже касается: видимость
/// решает список, как у `update_student_note`.
pub async fn set_price(
    db: &Db,
    student_id: i64,
    price: Option<i64>,
) -> Result<Result<Option<i64>, Refusal>> {
    if price.is_some_and(|v| v < 0) {
        return Ok(Err(Refusal::Invalid(BAD_PRICE.to_string())));
    }
    if !db.set_student_price(student_id, price).await? {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    }
    Ok(Ok(price))
}

/// Серии ученика: свои уроки и уроки групп, где он участник, только активные.
/// `first` переводится в местную дату репетитора; порядок — по дате первого урока.
pub async fn series(config: &Config, db: &Db, student_id: i64) -> Result<Vec<Series>> {
    Ok(db
        .student_series(student_id)
        .await?
        .into_iter()
        .map(|s| Series {
            series_id: s.series_id,
            title: s.title,
            lessons: s.lessons,
            first: config.local(s.first).date(),
        })
        .collect())
}

/// Новый счёт. Ученик должен быть активным; число занятий и сумма проверяются,
/// серия — принадлежать ученику (своя или его группы, только активные уроки).
/// Сумма и число занятий берутся как переданы: система ручная, цена×N не считается.
pub async fn create(
    config: &Config,
    db: &Db,
    student_id: i64,
    series_id: Option<i64>,
    lessons: i64,
    amount: i64,
    due: NaiveDate,
) -> Result<Result<Payment, Refusal>> {
    let Some(student) = db.student_by_id(student_id).await?.filter(|s| s.active) else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    if lessons <= 0 {
        return Ok(Err(Refusal::Invalid(BAD_LESSONS.to_string())));
    }
    if amount < 0 {
        return Ok(Err(Refusal::Invalid(BAD_AMOUNT.to_string())));
    }
    if let Some(sid) = series_id {
        let owns = series(config, db, student.id)
            .await?
            .iter()
            .any(|s| s.series_id == sid);
        if !owns {
            return Ok(Err(Refusal::NotFound(SERIES_GONE)));
        }
    }
    let payment = db
        .add_payment(student.id, series_id, lessons, amount, due, now_utc(config))
        .await?;
    Ok(Ok(payment))
}

/// Частичная правка счёта. Переход оплаты ставит/очищает `paid_at` атомарно в базе;
/// сервис проверяет только число занятий и сумму. Счёта нет — `PAYMENT_GONE`.
pub async fn update(
    config: &Config,
    db: &Db,
    payment_id: i64,
    patch: &PaymentPatch,
) -> Result<Result<Payment, Refusal>> {
    if patch.lessons.is_some_and(|v| v <= 0) {
        return Ok(Err(Refusal::Invalid(BAD_LESSONS.to_string())));
    }
    if patch.amount.is_some_and(|v| v < 0) {
        return Ok(Err(Refusal::Invalid(BAD_AMOUNT.to_string())));
    }
    let Some(payment) = db.update_payment(payment_id, patch, now_utc(config)).await? else {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    };
    Ok(Ok(payment))
}

/// Удаляет счёт вместе с отметками напоминаний. Счёта нет — `PAYMENT_GONE`.
pub async fn remove(db: &Db, payment_id: i64) -> Result<Result<(), Refusal>> {
    if !db.delete_payment(payment_id).await? {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    }
    Ok(Ok(()))
}

/// Статистика: оплачено за календарный месяц `paid_at` в поясе репетитора (границы
/// месяца переводятся в UTC) и не оплачено сейчас, без периода. Месяц — 1..=12.
pub async fn stats(
    config: &Config,
    db: &Db,
    year: i32,
    month: u32,
) -> Result<Result<PaymentStats, Refusal>> {
    // from_ymd_opt сам отсекает месяц вне 1..=12 и неверный год.
    let Some(start) = NaiveDate::from_ymd_opt(year, month, 1) else {
        return Ok(Err(Refusal::Invalid(BAD_MONTH.to_string())));
    };
    let next = match month {
        12 => NaiveDate::from_ymd_opt(year + 1, 1, 1),
        m => NaiveDate::from_ymd_opt(year, m + 1, 1),
    };
    let Some(next) = next else {
        return Ok(Err(Refusal::Invalid(BAD_MONTH.to_string())));
    };
    // Полночь местного начала месяца в UTC; earliest — как в service::to_utc.
    let bound = |d: NaiveDate| {
        config
            .timezone
            .from_local_datetime(&d.and_time(NaiveTime::MIN))
            .earliest()
            .map(|t| t.with_timezone(&Utc))
    };
    let (Some(from), Some(to)) = (bound(start), bound(next)) else {
        return Ok(Err(Refusal::Invalid(
            "Такого времени нет из-за перевода часов".to_string(),
        )));
    };
    Ok(Ok(db.payment_stats(from, to).await?))
}

/// Текущий счёт из списка по убыванию id (как `payments_for_student`): последний
/// неоплаченный, а если все оплачены — последний вообще. `None`, если список пуст.
pub fn current(payments: &[Payment]) -> Option<&Payment> {
    payments.iter().find(|p| !p.paid).or_else(|| payments.first())
}

/// Последний неоплаченный счёт из списка по убыванию id; `None`, если все оплачены
/// или список пуст. Для баннера ученика.
pub fn last_unpaid(payments: &[Payment]) -> Option<&Payment> {
    payments.iter().find(|p| !p.paid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{Student, User, Who};
    use chrono::{NaiveTime, TimeDelta, TimeZone};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-payments-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            id: 1,
            digest_time: None,
            timezone: chrono_tz::UTC,
            reminders: Vec::new(),
            payment_reminders: Vec::new(),
            day_start: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            day_end: NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            step_minutes: 60,
            lesson_minutes: 60,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
        }
    }

    /// Пояс репетитора UTC+3 без перевода часов: границы месяца сдвинуты относительно UTC.
    fn moscow() -> Config {
        Config { timezone: chrono_tz::Europe::Moscow, ..config() }
    }

    async fn pupil(db: &Db, id: i64, name: &str) -> Student {
        db.upsert_user(&User { id, username: None, name: name.to_string() })
            .await
            .unwrap();
        db.add_student(id, name, None).await.unwrap()
    }

    /// Урок 10:00–11:00 UTC указанного дня ноября 2026.
    fn nov(day: u32) -> UtcInterval {
        let start = Utc.with_ymd_and_hms(2026, 11, day, 10, 0, 0).unwrap();
        UtcInterval::new(start, start + TimeDelta::hours(1))
    }

    fn due() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, 15).unwrap()
    }

    #[tokio::test]
    async fn price_set_and_validated() {
        let (db, path) = open("price").await;
        let ivan = pupil(&db, 1, "Иван").await;

        // Отрицательная цена — отказ, в базе ничего не меняется.
        assert_eq!(
            set_price(&db, ivan.id, Some(-1)).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_PRICE.to_string())
        );
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, None);
        // Несуществующий ученик.
        assert_eq!(
            set_price(&db, 999, Some(100)).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Установка, ноль и очистка.
        assert_eq!(set_price(&db, ivan.id, Some(1500)).await.unwrap().unwrap(), Some(1500));
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, Some(1500));
        assert_eq!(set_price(&db, ivan.id, Some(0)).await.unwrap().unwrap(), Some(0));
        assert_eq!(set_price(&db, ivan.id, None).await.unwrap().unwrap(), None);
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, None);
        // Неактивного ученика цена тоже касается: видимость решает список.
        db.deactivate_student(ivan.user_id).await.unwrap();
        assert_eq!(set_price(&db, ivan.id, Some(700)).await.unwrap().unwrap(), Some(700));

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn create_validates_and_stores() {
        let (db, path) = open("create").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        let others = db.upsert_group("Другие").await.unwrap();
        db.toggle_member(others.id, maria.id).await.unwrap();

        // Своя серия Ивана, серия его группы и серия чужой группы.
        let Booking::Added(own) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await.unwrap()
        else { panic!("свободное время должно записаться") };
        let Booking::Added(group) = db
            .add_lessons(Who::Group(python.id), &[nov(4), nov(11)])
            .await.unwrap()
        else { panic!("свободное время должно записаться") };
        let Booking::Added(foreign) = db
            .add_lessons(Who::Group(others.id), &[nov(7), nov(14)])
            .await.unwrap()
        else { panic!("свободное время должно записаться") };

        // Ученик: несуществующий и неактивный.
        assert_eq!(
            create(&config, &db, 999, None, 1, 100, due()).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        db.deactivate_student(maria.user_id).await.unwrap();
        assert_eq!(
            create(&config, &db, maria.id, None, 1, 100, due()).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Число занятий и сумма.
        assert_eq!(
            create(&config, &db, ivan.id, None, 0, 100, due()).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_LESSONS.to_string())
        );
        assert_eq!(
            create(&config, &db, ivan.id, None, -2, 100, due()).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_LESSONS.to_string())
        );
        assert_eq!(
            create(&config, &db, ivan.id, None, 1, -1, due()).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_AMOUNT.to_string())
        );
        // Серия: чужая и несуществующая.
        assert_eq!(
            create(&config, &db, ivan.id, Some(foreign[0].id), 1, 100, due())
                .await.unwrap().unwrap_err(),
            Refusal::NotFound(SERIES_GONE)
        );
        assert_eq!(
            create(&config, &db, ivan.id, Some(99999), 1, 100, due())
                .await.unwrap().unwrap_err(),
            Refusal::NotFound(SERIES_GONE)
        );
        // Без серии, со своей и с групповой — создаются; сумма 0 допустима.
        let p = create(&config, &db, ivan.id, None, 4, 6000, due()).await.unwrap().unwrap();
        assert_eq!(p.student_id, ivan.id);
        assert_eq!(p.series_id, None);
        assert_eq!(p.lessons, 4);
        assert_eq!(p.amount, 6000);
        assert!(!p.paid);
        assert_eq!(p.paid_at, None);
        let own_p = create(&config, &db, ivan.id, Some(own[0].id), 2, 3000, due())
            .await.unwrap().unwrap();
        assert_eq!(own_p.series_id, Some(own[0].id));
        let group_p = create(&config, &db, ivan.id, Some(group[0].id), 2, 0, due())
            .await.unwrap().unwrap();
        assert_eq!(group_p.series_id, Some(group[0].id));
        assert_eq!(group_p.amount, 0);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn update_and_remove() {
        let (db, path) = open("update").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let p = create(&config, &db, ivan.id, None, 4, 6000, due()).await.unwrap().unwrap();

        // Несуществующий счёт и проверки полей.
        assert_eq!(
            update(&config, &db, 999, &PaymentPatch::default()).await.unwrap().unwrap_err(),
            Refusal::NotFound(PAYMENT_GONE)
        );
        assert_eq!(
            update(&config, &db, p.id, &PaymentPatch { lessons: Some(0), ..Default::default() })
                .await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_LESSONS.to_string())
        );
        assert_eq!(
            update(&config, &db, p.id, &PaymentPatch { amount: Some(-1), ..Default::default() })
                .await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_AMOUNT.to_string())
        );
        // Оплата ставит paid_at; повторная оплата и правка суммы его не меняют.
        let paid = update(&config, &db, p.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await.unwrap().unwrap();
        assert!(paid.paid);
        let paid_at = paid.paid_at.expect("оплата ставит paid_at");
        let again = update(&config, &db, p.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await.unwrap().unwrap();
        assert_eq!(again.paid_at, Some(paid_at));
        let edited = update(&config, &db, p.id, &PaymentPatch { amount: Some(5000), ..Default::default() })
            .await.unwrap().unwrap();
        assert_eq!(edited.amount, 5000);
        assert_eq!(edited.paid_at, Some(paid_at));
        // Снятие оплаты очищает paid_at.
        let unpaid = update(&config, &db, p.id, &PaymentPatch { paid: Some(false), ..Default::default() })
            .await.unwrap().unwrap();
        assert!(!unpaid.paid);
        assert_eq!(unpaid.paid_at, None);
        // Удаление.
        assert_eq!(remove(&db, p.id).await.unwrap(), Ok(()));
        assert!(db.payment_by_id(p.id).await.unwrap().is_none());
        assert_eq!(
            remove(&db, p.id).await.unwrap().unwrap_err(),
            Refusal::NotFound(PAYMENT_GONE)
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stats_month_bounds() {
        let (db, path) = open("stats").await;
        let config = moscow();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let d = due();

        // Границы ноября в Москве (UTC+3): 31.10 21:00Z .. 30.11 21:00Z.
        let before = Utc.with_ymd_and_hms(2026, 10, 31, 20, 59, 0).unwrap(); // 31.10 23:59 МСК — октябрь
        let start = Utc.with_ymd_and_hms(2026, 10, 31, 21, 0, 0).unwrap();   // 01.11 00:00 МСК — ноябрь
        let inside = Utc.with_ymd_and_hms(2026, 11, 15, 10, 0, 0).unwrap();
        let after = Utc.with_ymd_and_hms(2026, 11, 30, 21, 0, 0).unwrap();   // 01.12 00:00 МСК — декабрь

        let p1 = db.add_payment(ivan.id, None, 1, 1000, d, start).await.unwrap();
        db.update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, before)
            .await.unwrap();
        let p2 = db.add_payment(ivan.id, None, 1, 2000, d, start).await.unwrap();
        db.update_payment(p2.id, &PaymentPatch { paid: Some(true), ..Default::default() }, inside)
            .await.unwrap();
        let p3 = db.add_payment(ivan.id, None, 1, 3000, d, start).await.unwrap();
        db.update_payment(p3.id, &PaymentPatch { paid: Some(true), ..Default::default() }, after)
            .await.unwrap();
        // Неоплаченный счёт неактивного ученика тоже в долге.
        db.add_payment(maria.id, None, 1, 500, d, start).await.unwrap();
        db.deactivate_student(maria.user_id).await.unwrap();

        let nov_stats = stats(&config, &db, 2026, 11).await.unwrap().unwrap();
        assert_eq!(nov_stats.paid_count, 1); // только p2
        assert_eq!(nov_stats.paid_amount, 2000);
        assert_eq!(nov_stats.unpaid_count, 1); // Мария
        assert_eq!(nov_stats.unpaid_amount, 500);
        // Октябрь ловит p1, декабрь — p3.
        assert_eq!(stats(&config, &db, 2026, 10).await.unwrap().unwrap().paid_amount, 1000);
        assert_eq!(stats(&config, &db, 2026, 12).await.unwrap().unwrap().paid_amount, 3000);
        // Неверный месяц.
        assert_eq!(
            stats(&config, &db, 2026, 0).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_MONTH.to_string())
        );
        assert_eq!(
            stats(&config, &db, 2026, 13).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_MONTH.to_string())
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn series_local_first() {
        let (db, path) = open("series").await;
        let config = moscow();
        let ivan = pupil(&db, 1, "Иван").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();

        // 03.11 22:00 UTC = 04.11 01:00 МСК: местная дата первого урока — 4 ноября.
        let late = Utc.with_ymd_and_hms(2026, 11, 3, 22, 0, 0).unwrap();
        let slot = UtcInterval::new(late, late + TimeDelta::hours(1));
        let Booking::Added(own) = db
            .add_lessons(Who::Student(ivan.id), &[slot, nov(10)])
            .await.unwrap()
        else { panic!("свободное время должно записаться") };
        let Booking::Added(group) = db
            .add_lessons(Who::Group(python.id), &[nov(4), nov(11)])
            .await.unwrap()
        else { panic!("свободное время должно записаться") };

        let list = series(&config, &db, ivan.id).await.unwrap();
        assert_eq!(list.len(), 2);
        // Порядок по UTC-началу: своя (03.11 22:00Z) раньше группы (04.11 10:00Z).
        assert_eq!(list[0].series_id, own[0].id);
        assert_eq!(list[0].title, "Иван");
        assert_eq!(list[0].lessons, 2);
        assert_eq!(list[0].first, NaiveDate::from_ymd_opt(2026, 11, 4).unwrap());
        assert_eq!(list[1].series_id, group[0].id);
        assert_eq!(list[1].title, "👥 Python");
        assert_eq!(list[1].lessons, 2);
        assert_eq!(list[1].first, NaiveDate::from_ymd_opt(2026, 11, 4).unwrap());

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn current_and_last_unpaid() {
        let mk = |id: i64, paid: bool| Payment {
            id,
            student_id: 1,
            series_id: None,
            lessons: 1,
            amount: 100,
            due: due(),
            paid,
            paid_at: None,
            created_at: Utc::now(),
        };
        // Пусто.
        assert!(current(&[]).is_none());
        assert!(last_unpaid(&[]).is_none());
        // Список по убыванию id: [3 оплачен, 2 не оплачен, 1 не оплачен].
        let list = vec![mk(3, true), mk(2, false), mk(1, false)];
        assert_eq!(current(&list).unwrap().id, 2);
        assert_eq!(last_unpaid(&list).unwrap().id, 2);
        // Все оплачены: текущий — последний вообще, неоплаченных нет.
        let all_paid = vec![mk(3, true), mk(2, true)];
        assert_eq!(current(&all_paid).unwrap().id, 3);
        assert!(last_unpaid(&all_paid).is_none());
        // Один неоплаченный.
        let one = vec![mk(5, false)];
        assert_eq!(current(&one).unwrap().id, 5);
        assert_eq!(last_unpaid(&one).unwrap().id, 5);
    }
}