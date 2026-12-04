//! Оплаты занятий: цена ученика, счета за пакеты, статистика, настройки оплаты,
//! реквизиты, баннер оплат, чеки об оплате, журнал списаний, ручные правки и
//! решения по пропускам. Проверки и отказы здесь; экранов и HTTP нет.

use super::people::STUDENT_GONE;
use super::{Refusal, now_utc, save_upload};
use crate::config::Config;
use crate::db::{Db, PaymentPatch, StudentPaymentPatch};
use crate::models::{
    Consumption, ConsumptionHistory, ConsumptionReason, LessonDetails, LessonStatus, Payment,
    PaymentMode, PaymentReceipt, PaymentStats, PendingConsumption, ReceiptRole, ReminderRecipient,
    Student,
};
use crate::{notify, storage};
use anyhow::Result;
use chrono::{NaiveDate, NaiveTime, TimeZone, Utc};
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup, WebAppInfo},
};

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
/// Урока нет. HTTP 404.
pub const LESSON_GONE: &str = "Урок не найден";
/// Урок отменён: счёт за него не выставить. HTTP 409.
pub const LESSON_CANCELLED: &str = "Урок отменён";
/// Урок не адресован ученику: не его и не его группы. HTTP 422.
pub const LESSON_FOREIGN: &str = "Урок не принадлежит ученику";
/// Адрес отдачи QR-файла реквизитов (фиксирован планом, item 7).
pub const QR_URL: &str = "/api/payment-settings/qr";

/// Правка не ±1. HTTP 422.
pub const BAD_DELTA: &str = "Правка должна быть +1 или −1";
/// Счёт не оплачен: править остаток нельзя. HTTP 409.
pub const PAYMENT_UNPAID: &str = "Счёт не оплачен";
/// Остаток 0: списывать нечего. HTTP 422.
pub const BALANCE_EMPTY: &str = "На счёте нечего списывать";
/// Остаток равен числу занятий: возвращать нечего. HTTP 422.
pub const BALANCE_FULL: &str = "На счёте уже все занятия";
/// Строки журнала нет. HTTP 404.
pub const CONSUMPTION_GONE: &str = "Строки журнала нет";
/// Строка не pending: решение уже принято или это не пропуск. HTTP 409.
pub const NOT_PENDING: &str = "Строка не ожидает решения";
/// Нет оплаченного счёта с остатком для списания. HTTP 409.
pub const NO_BALANCE: &str = "Нет оплаченного счёта с остатком";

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
/// `lesson_id` — счёт за один урок (per_lesson): занятий ровно 1, урок активен,
/// ученик — получатель урока; групповой урок допустим (счёт на одного участника,
/// создаётся вручную). `due` остаётся клиентским.
/// Сумма и число занятий берутся как переданы: система ручная, цена×N не считается.
pub async fn create(
    config: &Config,
    db: &Db,
    student_id: i64,
    series_id: Option<i64>,
    lesson_id: Option<i64>,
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
    if let Some(lid) = lesson_id {
        // per_lesson: ровно одно занятие, урок активен, ученик — получатель.
        if lessons != 1 {
            return Ok(Err(Refusal::Invalid(BAD_LESSONS.to_string())));
        }
        let Some(lesson) = db.lesson(lid).await? else {
            return Ok(Err(Refusal::NotFound(LESSON_GONE)));
        };
        if lesson.status == LessonStatus::Cancelled {
            return Ok(Err(Refusal::Locked(LESSON_CANCELLED)));
        }
        if !db.lesson_recipients(lid).await?.contains(&student.user_id) {
            return Ok(Err(Refusal::Invalid(LESSON_FOREIGN.to_string())));
        }
    }
    let payment = db
        .add_payment(student.id, series_id, lesson_id, lessons, amount, due, now_utc(config))
        .await?;
    Ok(Ok(payment))
}

/// Частичная правка счёта. Переход оплаты ставит/очищает `paid_at` атомарно в базе;
/// счёт за урок (per_lesson) при оплате сразу получает строку журнала `paid`/−1
/// в той же транзакции (повторная оплата строку не дублирует, снятие оплаты не
/// убирает). Сервис проверяет только число занятий и сумму. Счёта нет — `PAYMENT_GONE`.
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
    let Some(payment) = db
        .update_payment_with_consumption(payment_id, patch, now_utc(config))
        .await?
    else {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    };
    Ok(Ok(payment))
}

/// Удаляет счёт вместе с отметками напоминаний, чеками и строками журнала;
/// файлы чеков убираются с диска после успешного удаления. Счёта нет — `PAYMENT_GONE`.
pub async fn remove(config: &Config, db: &Db, payment_id: i64) -> Result<Result<(), Refusal>> {
    let receipts = db.receipts_for_payment(payment_id).await?;
    if !db.delete_payment(payment_id).await? {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    }
    // Строки уже удалены: сбой уборки файла не отменяет удаление, только логируется.
    // Осиротевший файл инертен: папка загрузок не раздаётся статикой.
    for receipt in receipts {
        if let Err(err) = storage::remove(&config.uploads_dir, &receipt.path).await {
            log::warn!("Не удалось удалить файл чека {}: {err:#}", receipt.id);
        }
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

/// Настройки оплаты ученика; `parent_linked` — привязан активный родитель.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StudentSettings {
    pub individual: PaymentMode,
    pub group: PaymentMode,
    pub recipient: ReminderRecipient,
    pub parent_linked: bool,
}

/// Реквизиты репетитора для оплаты: телефон и QR.
/// `qr_url` — `Some(QR_URL)`, только когда QR сохранён, иначе `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentDetails {
    pub phone: Option<String>,
    pub qr_url: Option<&'static str>,
}

/// Баннер оплат для ученика и родителя: последний неоплаченный счёт,
/// реквизиты и признак «чек отправлен» по этому счёту.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaymentsBanner {
    pub payment: Option<Payment>,
    pub details: PaymentDetails,
    pub receipt_sent: bool,
}

/// Настройки оплаты ученика. Ученика нет — `STUDENT_GONE`. Неактивного ученика
/// настройки тоже касаются: видимость решает список, как у `set_price`.
pub async fn student_settings(db: &Db, student_id: i64) -> Result<Result<StudentSettings, Refusal>> {
    let Some(student) = db.student_by_id(student_id).await? else {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    };
    Ok(Ok(StudentSettings {
        individual: student.payment_mode_individual,
        group: student.payment_mode_group,
        recipient: student.payment_reminder_recipient,
        parent_linked: !db.parents_of_student(student.id).await?.is_empty(),
    }))
}

/// Частичная правка: `None` — поле не меняется. Ученика нет — `STUDENT_GONE`.
/// Значения типизированы: неверную строку отсекает serde на веб-границе (400).
pub async fn set_student_settings(
    db: &Db,
    student_id: i64,
    patch: &StudentPaymentPatch,
) -> Result<Result<StudentSettings, Refusal>> {
    if !db.update_student_payment_settings(student_id, patch).await? {
        return Ok(Err(Refusal::NotFound(STUDENT_GONE)));
    }
    student_settings(db, student_id).await
}

/// Реквизиты репетитора; отсутствие строки — все поля `None`.
pub async fn details(db: &Db) -> Result<PaymentDetails> {
    let settings = db.payment_settings().await?;
    Ok(PaymentDetails {
        phone: settings.phone,
        qr_url: settings.qr_path.is_some().then_some(QR_URL),
    })
}

/// Телефон: обрезка по краям, пустой — `None` (стирает). Сам номер не проверяется.
pub async fn set_phone(db: &Db, phone: Option<&str>) -> Result<PaymentDetails> {
    let phone = phone.map(str::trim).filter(|s| !s.is_empty());
    db.set_payment_phone(phone).await?;
    details(db).await
}

/// QR: только image/* (иначе `BAD_TYPE`), размер и имя — через `save_upload`
/// (`TOO_BIG`, пустое имя — «файл»). Заменяет старый файл: новый сохраняется,
/// строка обновляется, старый файл удаляется с диска. Телефон не трогает.
pub async fn set_qr(
    config: &Config,
    db: &Db,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<Result<PaymentDetails, Refusal>> {
    // QR — только картинка; pdf и прочее из whitelist storage не подходят.
    if !mime.trim().to_ascii_lowercase().starts_with("image/") {
        return Ok(Err(Refusal::Invalid(storage::BAD_TYPE.into())));
    }
    let (filename, _kind, stored) = match save_upload(config, filename, mime, bytes).await? {
        Ok(saved) => saved,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let old = db.payment_settings().await?;
    db.set_payment_qr(&stored.name, filename, mime, stored.size as i64).await?;
    if let Some(path) = old.qr_path {
        storage::remove(&config.uploads_dir, &path).await?;
    }
    Ok(Ok(details(db).await?))
}

/// Убирает QR из строки и с диска; идемпотентно, без строки — ничего не делает.
/// Телефон не трогает.
pub async fn remove_qr(config: &Config, db: &Db) -> Result<PaymentDetails> {
    let old = db.payment_settings().await?;
    db.clear_payment_qr().await?;
    if let Some(path) = old.qr_path {
        storage::remove(&config.uploads_dir, &path).await?;
    }
    details(db).await
}

/// Баннер: `last_unpaid` по `payments_for_student`, реквизиты, `receipt_sent` —
/// есть ли чек у возвращённого счёта. Нет неоплаченных — `payment: None`,
/// `receipt_sent: false`. Существование ученика и права проверяет маршрут
/// (`StudentCaller`, `parent::child`), не сервис.
pub async fn banner(db: &Db, student_id: i64) -> Result<PaymentsBanner> {
    let history = db.payments_for_student(student_id).await?;
    let payment = last_unpaid(&history).cloned();
    let receipt_sent = match &payment {
        Some(p) => db.receipt_count(p.id).await? > 0,
        None => false,
    };
    Ok(PaymentsBanner { payment, details: details(db).await?, receipt_sent })
}

/// Решение по пропуску без предупреждения. Строки JSON — `consume`/`forgive`
/// (item 7); неверную строку отсекает serde на веб-границе (400).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Resolution {
    Consume,
    Forgive,
}

/// Ручная правка ±1 вне автоматики (решение 7). Счёт должен принадлежать ученику
/// и быть оплачен; −1 — только при остатке > 0, +1 — только при остатке < lessons.
/// Строка журнала: reason `manual`, урок NULL. Возврат — форма истории списаний.
pub async fn manual(
    config: &Config,
    db: &Db,
    student_id: i64,
    payment_id: i64,
    delta: i64,
) -> Result<Result<ConsumptionHistory, Refusal>> {
    if delta != 1 && delta != -1 {
        return Ok(Err(Refusal::Invalid(BAD_DELTA.to_string())));
    }
    let Some(payment) = db.payment_by_id(payment_id).await? else {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    };
    // Чужой счёт выглядит как отсутствующий: чужие id не раскрываем.
    if payment.student_id != student_id {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    }
    if !payment.paid {
        return Ok(Err(Refusal::Locked(PAYMENT_UNPAID)));
    }
    let Some(remaining) = db.payment_balance(payment.id).await? else {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    };
    if delta == -1 && remaining <= 0 {
        return Ok(Err(Refusal::Invalid(BALANCE_EMPTY.to_string())));
    }
    if delta == 1 && remaining >= payment.lessons {
        return Ok(Err(Refusal::Invalid(BALANCE_FULL.to_string())));
    }
    let row = db
        .add_manual_consumption(payment.id, student_id, delta, now_utc(config))
        .await?;
    Ok(Ok(info(db, row).await?))
}

/// Решение по pending-строке (мягкое списание, решение 6): «списать» — FIFO
/// выбирается заново на момент решения, остаток обязателен; «простить» — остаток
/// не трогается. Обновляется та же строка, created_at остаётся временем очереди.
/// Только pending; повторное решение — NOT_PENDING (409).
pub async fn resolve(
    db: &Db,
    id: i64,
    decision: Resolution,
) -> Result<Result<ConsumptionHistory, Refusal>> {
    let Some(row) = db.consumption_by_id(id).await? else {
        return Ok(Err(Refusal::NotFound(CONSUMPTION_GONE)));
    };
    if row.reason != ConsumptionReason::Pending {
        return Ok(Err(Refusal::Locked(NOT_PENDING)));
    }
    let resolved = match decision {
        Resolution::Consume => {
            // FIFO заново: счёт очереди мог исчерпаться или сняться с оплаты.
            let Some(payment) = db.fifo_payment(row.student_id).await? else {
                return Ok(Err(Refusal::Locked(NO_BALANCE)));
            };
            db.burn_pending(id, payment.id).await?
        }
        Resolution::Forgive => db.forgive_pending(id).await?,
    };
    // None — строку успели решить параллельно (WHERE reason = 'pending').
    let Some(resolved) = resolved else {
        return Ok(Err(Refusal::Locked(NOT_PENDING)));
    };
    Ok(Ok(info(db, resolved).await?))
}

/// История списаний ученика, новые сверху, с началом урока (у ручных строк — None).
/// Существование ученика и права проверяет маршрут, не сервис.
pub async fn history(db: &Db, student_id: i64) -> Result<Vec<ConsumptionHistory>> {
    db.consumptions_for_student(student_id).await
}

/// Очередь «списать или простить»: pending-строки ученика, новые сверху,
/// с именем ученика и уроком. Права проверяет маршрут.
pub async fn pending(db: &Db, student_id: i64) -> Result<Vec<PendingConsumption>> {
    db.pending_consumptions(student_id).await
}

/// Строка журнала с началом урока — форма для истории и ответов API.
/// У ручных строк урока нет; у решённых он берётся из `Db::lesson`.
async fn info(db: &Db, row: Consumption) -> Result<ConsumptionHistory> {
    let lesson_start = match row.lesson_id {
        Some(lesson_id) => db.lesson(lesson_id).await?.map(|l| l.starts_at),
        None => None,
    };
    Ok(ConsumptionHistory {
        id: row.id,
        payment_id: row.payment_id,
        lesson_id: row.lesson_id,
        student_id: row.student_id,
        delta: row.delta,
        reason: row.reason,
        created_at: row.created_at,
        lesson_start,
    })
}

/// Чек об оплате счёта: только image/* или application/pdf (прочее из whitelist
/// storage не подходит), размер и имя — через `save_upload` (`TOO_BIG`, пустое
/// имя — «файл»). Счёт должен принадлежать ученику; чужой или отсутствующий —
/// `PAYMENT_GONE`. Загрузка не отмечает счёт оплаченным, не ограничена его
/// состоянием и не пишет строк журнала; чеков на счёт может быть несколько.
/// Репетитор получает одно уведомление с кнопкой в веб-приложение (только при
/// заданном WEBAPP_URL); недошедшее только логируется. Права вызывающего
/// (свой счёт ученика / счёт своего ребёнка) проверяет маршрут, не сервис.
pub async fn upload_receipt(
    bot: &Bot,
    config: &Config,
    db: &Db,
    student: &Student,
    payment_id: i64,
    role: ReceiptRole,
    uploader_id: i64,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> Result<Result<PaymentReceipt, Refusal>> {
    let Some(payment) = db.payment_by_id(payment_id).await? else {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    };
    // Чужой счёт выглядит как отсутствующий: чужие id не раскрываем.
    if payment.student_id != student.id {
        return Ok(Err(Refusal::NotFound(PAYMENT_GONE)));
    }
    // Чек — только картинка или pdf; office/zip/txt из whitelist storage не подходят.
    let lowered = mime.trim().to_ascii_lowercase();
    let base = lowered.split(';').next().unwrap_or("").trim();
    if !(base.starts_with("image/") || base == "application/pdf") {
        return Ok(Err(Refusal::Invalid(storage::BAD_TYPE.into())));
    }
    let (filename, _kind, stored) = match save_upload(config, filename, mime, bytes).await? {
        Ok(saved) => saved,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let receipt = db
        .add_receipt(
            payment.id,
            &stored.name,
            filename,
            mime,
            stored.size as i64,
            role,
            uploader_id,
            now_utc(config),
        )
        .await?;
    // Репетитору — одно сообщение за загрузку; недошедшее только логируется,
    // чек уже сохранён и виден в веб-приложении.
    let uploader = match role {
        ReceiptRole::Student => "ученик",
        ReceiptRole::Parent => "родитель",
    };
    let text = format!(
        "🧾 {}: получен чек об оплате на {} ₽ (загрузил {uploader})",
        student.name, payment.amount
    );
    match receipt_button(config, student.id) {
        Some(keyboard) => {
            notify::send_with(bot, config.id, text, keyboard).await;
        }
        None => {
            notify::send(bot, config.id, text).await;
        }
    }
    Ok(Ok(receipt))
}

/// Кнопка «Открыть оплаты» с глубокой ссылкой в веб-приложение; без WEBAPP_URL кнопки нет.
fn receipt_button(config: &Config, student_id: i64) -> Option<InlineKeyboardMarkup> {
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

/// Статус оплаты урока для подписи на экранах и в API. Своего флага оплаты у урока
/// нет: будущий урок показывает покрытие по режиму оплаты и счетам участника,
/// прошлый — строку журнала списаний (у группы — свод по активным участникам).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LessonPaid {
    Paid,
    Unpaid,
    NoInvoices,
    Consumed,
    Pending,
}

impl LessonPaid {
    /// Подпись для экранов бота и приложения.
    pub fn label(self) -> &'static str {
        match self {
            LessonPaid::Paid => "Оплачено занятие",
            LessonPaid::Unpaid => "Не оплачено",
            LessonPaid::NoInvoices => "Не выставлены счета",
            LessonPaid::Consumed => "Списано занятие",
            LessonPaid::Pending => "Пропуск, ждёт решения",
        }
    }

    /// Код для JSON API.
    pub fn code(self) -> &'static str {
        match self {
            LessonPaid::Paid => "paid",
            LessonPaid::Unpaid => "unpaid",
            LessonPaid::NoInvoices => "no_invoices",
            LessonPaid::Consumed => "consumed",
            LessonPaid::Pending => "pending",
        }
    }
}

/// Статус оплаты урока: будущий (ends_at > now) — покрытие по режиму участника
/// для этого вида урока (пакет с остатком или счёт за урок), прошлый — строка
/// журнала (списано / ждёт решения / не списано). У группы — свод по активным
/// участникам, у каждого свой режим. Отменённый урок считается как активный.
pub async fn lesson_status(
    config: &Config,
    db: &Db,
    lesson: &LessonDetails,
) -> Result<LessonPaid> {
    let past = lesson.ends_at <= now_utc(config);
    if let Some(student_id) = lesson.student_id {
        // Неактивного ученика badge тоже касается — как сегодня (без фильтра active).
        let state = match db.student_by_id(student_id).await? {
            Some(student) => member_status(db, lesson, &student, past).await?,
            None => LessonPaid::NoInvoices, // защита: по схеме урок всегда чей-то
        };
        return Ok(aggregate(&[state]));
    }
    if let Some(group_id) = lesson.group_id {
        let ids = db.group_member_ids(group_id).await?;
        let mut states = Vec::new();
        for student in db.active_students().await?.into_iter().filter(|s| ids.contains(&s.id)) {
            states.push(member_status(db, lesson, &student, past).await?);
        }
        return Ok(aggregate(&states));
    }
    // По схеме урок всегда чей-то; защита на случай невозможного сочетания.
    Ok(LessonPaid::NoInvoices)
}

/// Состояние одного участника: прошлый урок — журнал, будущий — покрытие по режиму.
async fn member_status(
    db: &Db,
    lesson: &LessonDetails,
    student: &Student,
    past: bool,
) -> Result<LessonPaid> {
    if past {
        return Ok(match db.consumption_for_lesson(lesson.id, student.id).await? {
            Some(row) if row.delta == -1 => LessonPaid::Consumed,
            Some(row) if row.reason == ConsumptionReason::Pending => LessonPaid::Pending,
            _ => LessonPaid::Unpaid, // прощено (0) или строки нет
        });
    }
    let mode = if lesson.group_id.is_some() {
        student.payment_mode_group
    } else {
        student.payment_mode_individual
    };
    match mode {
        PaymentMode::Package => Ok(if db.fifo_payment(student.id).await?.is_some() {
            LessonPaid::Paid
        } else if db.payments_for_student(student.id).await?.is_empty() {
            LessonPaid::NoInvoices
        } else {
            LessonPaid::Unpaid
        }),
        PaymentMode::PerLesson => Ok(match db.payment_for_lesson(student.id, lesson.id).await? {
            Some(p) if p.paid => LessonPaid::Paid,
            Some(_) => LessonPaid::Unpaid,
            None => LessonPaid::NoInvoices,
        }),
    }
}

/// Свод по состояниям участников: пустой список (нет активных участников) —
/// «не выставлены»; одинаковое состояние у всех — оно самое; смесь с pending —
/// «ждёт решения» (решение репетитора ещё не принято); иначе — «не оплачено».
fn aggregate(states: &[LessonPaid]) -> LessonPaid {
    let Some(first) = states.first() else { return LessonPaid::NoInvoices };
    if states.iter().all(|s| s == first) {
        return *first;
    }
    if states.contains(&LessonPaid::Pending) {
        return LessonPaid::Pending;
    }
    LessonPaid::Unpaid
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{Booking, UtcInterval};
    use crate::models::{
        Attendance, ConsumptionReason, LessonStatus, PaymentSettings, ReceiptRole, Student, User,
        Who,
    };
    use crate::web::testing;
    use chrono::{NaiveTime, TimeDelta, TimeZone};
    use std::sync::{Arc, Mutex};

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
            homework_reminders: Vec::new(),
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
            fcm_service_account: None,
        }
    }

    /// Пояс репетитора UTC+3 без перевода часов: границы месяца сдвинуты относительно UTC.
    fn moscow() -> Config {
        Config { timezone: chrono_tz::Europe::Moscow, ..config() }
    }

    /// Конфиг с временной папкой загрузок для проверок QR-файла.
    fn uploads_config(name: &str) -> Config {
        Config {
            uploads_dir: std::env::temp_dir().join(format!(
                "bot-test-payments-{name}-uploads-{}",
                std::process::id()
            )),
            ..config()
        }
    }

    /// Бот с поддельным Bot API: отправленные сообщения пишутся в журнал.
    async fn stub_bot(log: Arc<Mutex<Vec<serde_json::Value>>>) -> Bot {
        Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await)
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

    /// Урок без записи в базе: только для путей, где `lesson_status` не читает журнал
    /// и счета (урок без ученика и группы). Настоящие уроки статуса — `status_lesson`.
    fn lesson_of(student_id: Option<i64>, group_id: Option<i64>) -> LessonDetails {
        let slot = nov(3);
        LessonDetails {
            id: 1,
            starts_at: slot.start,
            ends_at: slot.end,
            series_id: None,
            status: LessonStatus::Active,
            student_id,
            group_id,
            title: "Урок".into(),
            stream_url: None,
            attendance: None,
            homework_due: None,
        }
    }

    /// Реальный урок в базе: журнал и per_lesson-счета ссылаются на lessons.id.
    async fn status_lesson(db: &Db, who: Who, ends_at: chrono::DateTime<Utc>) -> LessonDetails {
        let slot = UtcInterval::new(ends_at - TimeDelta::hours(1), ends_at);
        let Booking::Added(ls) = db.add_lessons(who, &[slot]).await.unwrap() else {
            panic!("свободное время должно записаться")
        };
        db.lesson(ls[0].id).await.unwrap().unwrap()
    }

    /// Счёт ученика; `paid` сразу отмечает оплату, как это делает репетитор.
    async fn invoice(db: &Db, student_id: i64, paid: bool) -> Payment {
        let p = db.add_payment(student_id, None, None, 4, 6000, due(), Utc::now()).await.unwrap();
        if paid {
            db.update_payment(p.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
                .await
                .unwrap();
        }
        p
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
            create(&config, &db, 999, None, None, 1, 100, due()).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        db.deactivate_student(maria.user_id).await.unwrap();
        assert_eq!(
            create(&config, &db, maria.id, None, None, 1, 100, due()).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Число занятий и сумма.
        assert_eq!(
            create(&config, &db, ivan.id, None, None, 0, 100, due()).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_LESSONS.to_string())
        );
        assert_eq!(
            create(&config, &db, ivan.id, None, None, -2, 100, due()).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_LESSONS.to_string())
        );
        assert_eq!(
            create(&config, &db, ivan.id, None, None, 1, -1, due()).await.unwrap().unwrap_err(),
            Refusal::Invalid(BAD_AMOUNT.to_string())
        );
        // Серия: чужая и несуществующая.
        assert_eq!(
            create(&config, &db, ivan.id, Some(foreign[0].id), None, 1, 100, due())
                .await.unwrap().unwrap_err(),
            Refusal::NotFound(SERIES_GONE)
        );
        assert_eq!(
            create(&config, &db, ivan.id, Some(99999), None, 1, 100, due())
                .await.unwrap().unwrap_err(),
            Refusal::NotFound(SERIES_GONE)
        );
        // Без серии, со своей и с групповой — создаются; сумма 0 допустима.
        let p = create(&config, &db, ivan.id, None, None, 4, 6000, due()).await.unwrap().unwrap();
        assert_eq!(p.student_id, ivan.id);
        assert_eq!(p.series_id, None);
        assert_eq!(p.lessons, 4);
        assert_eq!(p.amount, 6000);
        assert!(!p.paid);
        assert_eq!(p.paid_at, None);
        let own_p = create(&config, &db, ivan.id, Some(own[0].id), None, 2, 3000, due())
            .await.unwrap().unwrap();
        assert_eq!(own_p.series_id, Some(own[0].id));
        let group_p = create(&config, &db, ivan.id, Some(group[0].id), None, 2, 0, due())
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
        let p = create(&config, &db, ivan.id, None, None, 4, 6000, due()).await.unwrap().unwrap();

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
        assert_eq!(remove(&config, &db, p.id).await.unwrap(), Ok(()));
        assert!(db.payment_by_id(p.id).await.unwrap().is_none());
        assert_eq!(
            remove(&config, &db, p.id).await.unwrap().unwrap_err(),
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

        let p1 = db.add_payment(ivan.id, None, None, 1, 1000, d, start).await.unwrap();
        db.update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, before)
            .await.unwrap();
        let p2 = db.add_payment(ivan.id, None, None, 1, 2000, d, start).await.unwrap();
        db.update_payment(p2.id, &PaymentPatch { paid: Some(true), ..Default::default() }, inside)
            .await.unwrap();
        let p3 = db.add_payment(ivan.id, None, None, 1, 3000, d, start).await.unwrap();
        db.update_payment(p3.id, &PaymentPatch { paid: Some(true), ..Default::default() }, after)
            .await.unwrap();
        // Неоплаченный счёт неактивного ученика тоже в долге.
        db.add_payment(maria.id, None, None, 1, 500, d, start).await.unwrap();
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
            lesson_id: None,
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

    #[test]
    fn lesson_paid_labels_and_codes() {
        // Точные тексты подписи и коды JSON: их потребляют бот, API и приложение.
        assert_eq!(LessonPaid::Paid.label(), "Оплачено занятие");
        assert_eq!(LessonPaid::Paid.code(), "paid");
        assert_eq!(LessonPaid::Unpaid.label(), "Не оплачено");
        assert_eq!(LessonPaid::Unpaid.code(), "unpaid");
        assert_eq!(LessonPaid::NoInvoices.label(), "Не выставлены счета");
        assert_eq!(LessonPaid::NoInvoices.code(), "no_invoices");
        assert_eq!(LessonPaid::Consumed.label(), "Списано занятие");
        assert_eq!(LessonPaid::Consumed.code(), "consumed");
        assert_eq!(LessonPaid::Pending.label(), "Пропуск, ждёт решения");
        assert_eq!(LessonPaid::Pending.code(), "pending");
    }

    #[test]
    fn aggregate_states() {
        // Пустой список (в группе нет активных участников) и счета отсутствуют у всех.
        assert_eq!(aggregate(&[]), LessonPaid::NoInvoices);
        assert_eq!(aggregate(&[LessonPaid::NoInvoices]), LessonPaid::NoInvoices);
        assert_eq!(
            aggregate(&[LessonPaid::NoInvoices, LessonPaid::NoInvoices]),
            LessonPaid::NoInvoices
        );
        // Оплачено только когда счёт есть и оплачен у каждого.
        assert_eq!(aggregate(&[LessonPaid::Paid]), LessonPaid::Paid);
        assert_eq!(
            aggregate(&[LessonPaid::Paid, LessonPaid::Paid]),
            LessonPaid::Paid
        );
        // Неоплаченное покрытие у кого-то — «не оплачено».
        assert_eq!(aggregate(&[LessonPaid::Unpaid]), LessonPaid::Unpaid);
        assert_eq!(
            aggregate(&[LessonPaid::Paid, LessonPaid::Unpaid]),
            LessonPaid::Unpaid
        );
        // Смесь оплаченных и отсутствующих счетов — никогда не «оплачено».
        assert_eq!(
            aggregate(&[LessonPaid::Paid, LessonPaid::NoInvoices]),
            LessonPaid::Unpaid
        );
        assert_eq!(
            aggregate(&[LessonPaid::Unpaid, LessonPaid::NoInvoices]),
            LessonPaid::Unpaid
        );
        // Списано у всех — «списано».
        assert_eq!(aggregate(&[LessonPaid::Consumed]), LessonPaid::Consumed);
        assert_eq!(
            aggregate(&[LessonPaid::Consumed, LessonPaid::Consumed]),
            LessonPaid::Consumed
        );
        // Пропуск у всех — «ждёт решения».
        assert_eq!(aggregate(&[LessonPaid::Pending]), LessonPaid::Pending);
        assert_eq!(
            aggregate(&[LessonPaid::Pending, LessonPaid::Pending]),
            LessonPaid::Pending
        );
        // Смесь с pending — решение репетитора ещё не принято.
        assert_eq!(
            aggregate(&[LessonPaid::Consumed, LessonPaid::Pending]),
            LessonPaid::Pending
        );
        assert_eq!(
            aggregate(&[LessonPaid::Pending, LessonPaid::Unpaid]),
            LessonPaid::Pending
        );
        assert_eq!(
            aggregate(&[LessonPaid::Consumed, LessonPaid::Consumed, LessonPaid::Pending]),
            LessonPaid::Pending
        );
        // Списано и не списано без pending — «не оплачено».
        assert_eq!(
            aggregate(&[LessonPaid::Consumed, LessonPaid::Unpaid]),
            LessonPaid::Unpaid
        );
    }

    #[tokio::test]
    async fn future_package_coverage() {
        let (db, path) = open("lesson-status-future-package").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let lesson =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) + TimeDelta::days(1)).await;

        // Счетов нет.
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::NoInvoices);
        // Неоплаченный счёт.
        let p = invoice(&db, ivan.id, false).await;
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Unpaid);
        // Оплата.
        db.update_payment(p.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await.unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);
        // Новый неоплаченный счёт не важен: будущий урок покрывает оплаченный пакет
        // с остатком, а не последний счёт.
        invoice(&db, ivan.id, false).await;
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);
        // Защита: урок без ученика и без группы (по схеме невозможен).
        assert_eq!(
            lesson_status(&config, &db, &lesson_of(None, None)).await.unwrap(),
            LessonPaid::NoInvoices
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn future_package_exhausted() {
        let (db, path) = open("lesson-status-package-exhausted").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let lesson =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) + TimeDelta::days(1)).await;
        let p = db
            .add_payment(ivan.id, None, None, 1, 1500, due(), Utc::now())
            .await
            .unwrap();
        db.update_payment(p.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);
        // Остаток 0: оплаченный счёт урок больше не покрывает.
        db.add_manual_consumption(p.id, ivan.id, -1, Utc::now()).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Unpaid);
        // Ручная правка +1 возвращает занятие в пакет.
        db.add_manual_consumption(p.id, ivan.id, 1, Utc::now()).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn future_per_lesson_coverage() {
        let (db, path) = open("lesson-status-future-per-lesson").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        db.update_student_payment_settings(
            ivan.id,
            &StudentPaymentPatch {
                individual: Some(PaymentMode::PerLesson),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let lesson =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) + TimeDelta::days(1)).await;

        // Счёт за урок не выставлен — оплаченный пакет в этом режиме не считается.
        invoice(&db, ivan.id, true).await;
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::NoInvoices);
        // Неоплаченный счёт за урок.
        let p = db
            .add_payment(ivan.id, None, Some(lesson.id), 1, 1500, due(), Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Unpaid);
        // Оплата.
        db.update_payment(p.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);
        // У другого урока своего счёта нет.
        let other =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) + TimeDelta::days(2)).await;
        assert_eq!(lesson_status(&config, &db, &other).await.unwrap(), LessonPaid::NoInvoices);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn past_ledger_state() {
        let (db, path) = open("lesson-status-past").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, true).await;
        let past =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) - TimeDelta::hours(1)).await;

        // Отметка о посещении не решает: строки журнала нет — «не оплачено».
        db.set_attendance(past.id, Some(Attendance::Attended)).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &past).await.unwrap(), LessonPaid::Unpaid);
        // Строка −1 — «списано».
        db.insert_consumption(p.id, Some(past.id), ivan.id, -1, ConsumptionReason::Attended, Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &past).await.unwrap(), LessonPaid::Consumed);

        // Pending-строка — «ждёт решения»; решение «списать» — «списано».
        let waiting =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) - TimeDelta::hours(3)).await;
        db.insert_consumption(p.id, Some(waiting.id), ivan.id, 0, ConsumptionReason::Pending, Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &waiting).await.unwrap(), LessonPaid::Pending);
        let row = db.consumption_for_lesson(waiting.id, ivan.id).await.unwrap().unwrap();
        db.burn_pending(row.id, p.id).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &waiting).await.unwrap(), LessonPaid::Consumed);

        // Решение «простить» — строка 0, «не оплачено».
        let forgiven =
            status_lesson(&db, Who::Student(ivan.id), now_utc(&config) - TimeDelta::hours(5)).await;
        db.insert_consumption(p.id, Some(forgiven.id), ivan.id, 0, ConsumptionReason::Pending, Utc::now())
            .await
            .unwrap();
        let row = db.consumption_for_lesson(forgiven.id, ivan.id).await.unwrap().unwrap();
        db.forgive_pending(row.id).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &forgiven).await.unwrap(), LessonPaid::Unpaid);

        // Ученик на per_lesson: прошлый урок тоже решает журнал.
        let maria = pupil(&db, 2, "Мария").await;
        db.update_student_payment_settings(
            maria.id,
            &StudentPaymentPatch {
                individual: Some(PaymentMode::PerLesson),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let paid_lesson =
            status_lesson(&db, Who::Student(maria.id), now_utc(&config) - TimeDelta::hours(7)).await;
        let per = db
            .add_payment(maria.id, None, Some(paid_lesson.id), 1, 1500, due(), Utc::now())
            .await
            .unwrap();
        db.update_payment(per.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await
            .unwrap();
        db.insert_consumption(
            per.id,
            Some(paid_lesson.id),
            maria.id,
            -1,
            ConsumptionReason::Paid,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(
            lesson_status(&config, &db, &paid_lesson).await.unwrap(),
            LessonPaid::Consumed
        );
        // Неоплаченный счёт за урок и никакой строки — «не оплачено».
        let unpaid_lesson =
            status_lesson(&db, Who::Student(maria.id), now_utc(&config) - TimeDelta::hours(9)).await;
        db.add_payment(maria.id, None, Some(unpaid_lesson.id), 1, 1500, due(), Utc::now())
            .await
            .unwrap();
        assert_eq!(
            lesson_status(&config, &db, &unpaid_lesson).await.unwrap(),
            LessonPaid::Unpaid
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_mixed_modes() {
        let (db, path) = open("lesson-status-group-mixed").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        db.update_student_payment_settings(
            maria.id,
            &StudentPaymentPatch { group: Some(PaymentMode::PerLesson), ..Default::default() },
        )
        .await
        .unwrap();
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let lesson =
            status_lesson(&db, Who::Group(python.id), now_utc(&config) + TimeDelta::days(1)).await;

        // Иван покрыт пакетом, у Марии счёта за урок нет: смесь оплаченного и отсутствующего.
        invoice(&db, ivan.id, true).await;
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Unpaid);
        // Неоплаченный счёт Марии за урок.
        let p = db
            .add_payment(maria.id, None, Some(lesson.id), 1, 1500, due(), Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Unpaid);
        // Все активные участники покрыты.
        db.update_payment(p.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await
            .unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);
        // Неактивная участница не считается.
        db.deactivate_student(maria.user_id).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &lesson).await.unwrap(), LessonPaid::Paid);
        // Совсем пустая группа.
        let empty = db.upsert_group("Пустая").await.unwrap();
        let none =
            status_lesson(&db, Who::Group(empty.id), now_utc(&config) + TimeDelta::days(2)).await;
        assert_eq!(lesson_status(&config, &db, &none).await.unwrap(), LessonPaid::NoInvoices);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_past_aggregation() {
        let (db, path) = open("lesson-status-group-past").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let p_ivan = invoice(&db, ivan.id, true).await;
        let p_maria = invoice(&db, maria.id, true).await;

        // Иван списан, у Марии пропуск ждёт решения: решение ещё не принято.
        let past =
            status_lesson(&db, Who::Group(python.id), now_utc(&config) - TimeDelta::hours(1)).await;
        db.insert_consumption(
            p_ivan.id,
            Some(past.id),
            ivan.id,
            -1,
            ConsumptionReason::Attended,
            Utc::now(),
        )
        .await
        .unwrap();
        db.insert_consumption(
            p_maria.id,
            Some(past.id),
            maria.id,
            0,
            ConsumptionReason::Pending,
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(lesson_status(&config, &db, &past).await.unwrap(), LessonPaid::Pending);
        // Решение «списать»: теперь списано у всех.
        let row = db.consumption_for_lesson(past.id, maria.id).await.unwrap().unwrap();
        db.burn_pending(row.id, p_maria.id).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &past).await.unwrap(), LessonPaid::Consumed);

        // Списано у Ивана и прощено у Марии — не одинаково и не pending.
        let mixed =
            status_lesson(&db, Who::Group(python.id), now_utc(&config) - TimeDelta::hours(3)).await;
        db.insert_consumption(
            p_ivan.id,
            Some(mixed.id),
            ivan.id,
            -1,
            ConsumptionReason::Attended,
            Utc::now(),
        )
        .await
        .unwrap();
        db.insert_consumption(
            p_maria.id,
            Some(mixed.id),
            maria.id,
            0,
            ConsumptionReason::Pending,
            Utc::now(),
        )
        .await
        .unwrap();
        let row = db.consumption_for_lesson(mixed.id, maria.id).await.unwrap().unwrap();
        db.forgive_pending(row.id).await.unwrap();
        assert_eq!(lesson_status(&config, &db, &mixed).await.unwrap(), LessonPaid::Unpaid);

        // Строк журнала нет ни у кого — «не оплачено».
        let none =
            status_lesson(&db, Who::Group(python.id), now_utc(&config) - TimeDelta::hours(5)).await;
        assert_eq!(lesson_status(&config, &db, &none).await.unwrap(), LessonPaid::Unpaid);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_status_boundary_and_cancelled() {
        let (db, path) = open("lesson-status-boundary").await;
        let config = moscow();
        let ivan = pupil(&db, 1, "Иван").await;
        invoice(&db, ivan.id, true).await;
        // Граница: урок кончился ровно сейчас — уже прошлый, журнала нет.
        let now = now_utc(&config);
        let boundary = status_lesson(&db, Who::Student(ivan.id), now).await;
        assert_eq!(lesson_status(&config, &db, &boundary).await.unwrap(), LessonPaid::Unpaid);
        // Отменённый прошлый урок без строки журнала — как активный.
        db.cancel_lesson(boundary.id).await.unwrap();
        let boundary = db.lesson(boundary.id).await.unwrap().unwrap();
        assert_eq!(lesson_status(&config, &db, &boundary).await.unwrap(), LessonPaid::Unpaid);

        // Урок через час — будущий, покрытие.
        let future = status_lesson(&db, Who::Student(ivan.id), now + TimeDelta::hours(1)).await;
        assert_eq!(lesson_status(&config, &db, &future).await.unwrap(), LessonPaid::Paid);
        // Отменённый будущий урок — тоже как активный.
        db.cancel_lesson(future.id).await.unwrap();
        let future = db.lesson(future.id).await.unwrap().unwrap();
        assert_eq!(lesson_status(&config, &db, &future).await.unwrap(), LessonPaid::Paid);

        // Идущий сейчас урок (начался, не кончился) — ещё на стороне покрытия.
        let ongoing = status_lesson(&db, Who::Student(ivan.id), now + TimeDelta::minutes(30)).await;
        assert_eq!(lesson_status(&config, &db, &ongoing).await.unwrap(), LessonPaid::Paid);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_settings_patch_and_parent_linked() {
        let (db, path) = open("student-settings").await;
        let ivan = pupil(&db, 1, "Иван").await;

        // По умолчанию: пакет, пакет, напоминание ученику, родителя нет.
        assert_eq!(
            student_settings(&db, ivan.id).await.unwrap().unwrap(),
            StudentSettings {
                individual: PaymentMode::Package,
                group: PaymentMode::Package,
                recipient: ReminderRecipient::Student,
                parent_linked: false,
            }
        );
        // Полная правка.
        let patch = StudentPaymentPatch {
            individual: Some(PaymentMode::PerLesson),
            group: Some(PaymentMode::PerLesson),
            recipient: Some(ReminderRecipient::Parent),
        };
        assert_eq!(
            set_student_settings(&db, ivan.id, &patch).await.unwrap().unwrap(),
            StudentSettings {
                individual: PaymentMode::PerLesson,
                group: PaymentMode::PerLesson,
                recipient: ReminderRecipient::Parent,
                parent_linked: false,
            }
        );
        let stored = db.student_by_id(ivan.id).await.unwrap().unwrap();
        assert_eq!(stored.payment_mode_individual, PaymentMode::PerLesson);
        assert_eq!(stored.payment_mode_group, PaymentMode::PerLesson);
        assert_eq!(stored.payment_reminder_recipient, ReminderRecipient::Parent);
        // Частичная правка: режимы не меняются.
        let settings = set_student_settings(
            &db,
            ivan.id,
            &StudentPaymentPatch { recipient: Some(ReminderRecipient::Both), ..Default::default() },
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(settings.individual, PaymentMode::PerLesson);
        assert_eq!(settings.group, PaymentMode::PerLesson);
        assert_eq!(settings.recipient, ReminderRecipient::Both);
        // Пустая правка ничего не меняет.
        let settings = set_student_settings(&db, ivan.id, &StudentPaymentPatch::default())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(settings.individual, PaymentMode::PerLesson);
        assert_eq!(settings.recipient, ReminderRecipient::Both);
        // Несуществующий ученик.
        assert_eq!(
            student_settings(&db, 999).await.unwrap().unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        assert_eq!(
            set_student_settings(&db, 999, &StudentPaymentPatch::default())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );
        // Привязанный активный родитель; после отвязки — снова false.
        let olga = testing::parent(&db, 10, "Ольга").await;
        db.link_child(olga.id, ivan.id).await.unwrap();
        assert!(student_settings(&db, ivan.id).await.unwrap().unwrap().parent_linked);
        assert!(
            set_student_settings(&db, ivan.id, &StudentPaymentPatch::default())
                .await
                .unwrap()
                .unwrap()
                .parent_linked
        );
        db.unlink_child(olga.id, ivan.id).await.unwrap();
        assert!(!student_settings(&db, ivan.id).await.unwrap().unwrap().parent_linked);
        // Неактивного ученика настройки тоже касаются: как у set_price.
        db.deactivate_student(ivan.user_id).await.unwrap();
        assert!(student_settings(&db, ivan.id).await.unwrap().is_ok());
        assert!(
            set_student_settings(
                &db,
                ivan.id,
                &StudentPaymentPatch {
                    recipient: Some(ReminderRecipient::Student),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
            .is_ok()
        );

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn payment_enums_json_strings() {
        // Точные строки JSON: их хранит база (CHECK) и ждёт приложение.
        assert_eq!(serde_json::to_string(&PaymentMode::Package).unwrap(), "\"package\"");
        assert_eq!(serde_json::to_string(&PaymentMode::PerLesson).unwrap(), "\"per_lesson\"");
        assert_eq!(serde_json::to_string(&ReminderRecipient::Student).unwrap(), "\"student\"");
        assert_eq!(serde_json::to_string(&ReminderRecipient::Both).unwrap(), "\"both\"");
        assert_eq!(serde_json::to_string(&ReminderRecipient::Parent).unwrap(), "\"parent\"");
        // Разбор всех вариантов.
        assert_eq!(serde_json::from_str::<PaymentMode>("\"package\"").unwrap(), PaymentMode::Package);
        assert_eq!(
            serde_json::from_str::<PaymentMode>("\"per_lesson\"").unwrap(),
            PaymentMode::PerLesson
        );
        assert_eq!(
            serde_json::from_str::<ReminderRecipient>("\"student\"").unwrap(),
            ReminderRecipient::Student
        );
        assert_eq!(
            serde_json::from_str::<ReminderRecipient>("\"both\"").unwrap(),
            ReminderRecipient::Both
        );
        assert_eq!(
            serde_json::from_str::<ReminderRecipient>("\"parent\"").unwrap(),
            ReminderRecipient::Parent
        );
        // Неизвестные строки отсекаются на границе типа (веб: 400 «Неверный запрос»).
        assert!(serde_json::from_str::<PaymentMode>("\"weekly\"").is_err());
        assert!(serde_json::from_str::<ReminderRecipient>("\"tutor\"").is_err());
        assert!(serde_json::from_str::<PaymentMode>("\"\"").is_err());
    }

    #[tokio::test]
    async fn details_phone_trim_and_clear() {
        let (db, path) = open("details-phone").await;
        assert_eq!(details(&db).await.unwrap(), PaymentDetails { phone: None, qr_url: None });
        // Обрезка по краям; сохраняет сервис, база пишет как передано.
        let set = set_phone(&db, Some("  +7 999 123-45-67  ")).await.unwrap();
        assert_eq!(set, PaymentDetails { phone: Some("+7 999 123-45-67".into()), qr_url: None });
        assert_eq!(
            db.payment_settings().await.unwrap().phone,
            Some("+7 999 123-45-67".to_string())
        );
        // Внутренние пробелы сохраняются.
        let set = set_phone(&db, Some(" +7 999 123 45 67 ")).await.unwrap();
        assert_eq!(set.phone, Some("+7 999 123 45 67".to_string()));
        // Только пробелы стирают телефон.
        let set = set_phone(&db, Some("   ")).await.unwrap();
        assert_eq!(set.phone, None);
        assert_eq!(db.payment_settings().await.unwrap().phone, None);
        // Повторная установка и явная очистка.
        set_phone(&db, Some("123")).await.unwrap();
        assert_eq!(set_phone(&db, None).await.unwrap().phone, None);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn qr_set_replace_remove_files() {
        let (db, path) = open("details-qr").await;
        let config = uploads_config("qr");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);

        // Пустая база: удаление ничего не создаёт.
        assert_eq!(
            remove_qr(&config, &db).await.unwrap(),
            PaymentDetails { phone: None, qr_url: None }
        );
        assert_eq!(db.payment_settings().await.unwrap(), PaymentSettings::default());
        // Телефон переживает все операции с QR.
        set_phone(&db, Some("+7 999 123-45-67")).await.unwrap();
        let phone = Some("+7 999 123-45-67".to_string());

        // Первый QR: имя обрезано, размер записан, файл на диске.
        assert_eq!(
            set_qr(&config, &db, "  qr.png  ", "image/png", b"qr-one").await.unwrap().unwrap(),
            PaymentDetails { phone: phone.clone(), qr_url: Some(QR_URL) }
        );
        let row = db.payment_settings().await.unwrap();
        assert_eq!(row.qr_filename, Some("qr.png".to_string()));
        assert_eq!(row.qr_mime, Some("image/png".to_string()));
        assert_eq!(row.qr_size, Some("qr-one".len() as i64));
        let first_path = row.qr_path.clone().unwrap();
        assert!(storage::path(&config.uploads_dir, &first_path).exists());

        // Замена: старый файл удалён, новый на месте, строка заменена, телефон сохранён.
        let set =
            set_qr(&config, &db, "qr2.jpg", "image/jpeg", b"qr-two-longer").await.unwrap().unwrap();
        assert_eq!(set, PaymentDetails { phone: phone.clone(), qr_url: Some(QR_URL) });
        assert!(!storage::path(&config.uploads_dir, &first_path).exists());
        let row = db.payment_settings().await.unwrap();
        assert_eq!(row.qr_filename, Some("qr2.jpg".to_string()));
        assert_eq!(row.qr_mime, Some("image/jpeg".to_string()));
        assert_eq!(row.qr_size, Some("qr-two-longer".len() as i64));
        let second_path = row.qr_path.clone().unwrap();
        assert!(storage::path(&config.uploads_dir, &second_path).exists());
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 1);

        // PDF и прочее вне image/* — отказ, строка и файлы не меняются.
        assert_eq!(
            set_qr(&config, &db, "check.pdf", "application/pdf", b"%PDF")
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(storage::BAD_TYPE.to_string())
        );
        assert_eq!(
            set_qr(&config, &db, "page.html", "text/html", b"<p>").await.unwrap().unwrap_err(),
            Refusal::Invalid(storage::BAD_TYPE.to_string())
        );
        // Слишком большой файл — отказ.
        let big = vec![0u8; storage::MAX_SIZE + 1];
        assert_eq!(
            set_qr(&config, &db, "big.png", "image/png", &big).await.unwrap().unwrap_err(),
            Refusal::Invalid(storage::TOO_BIG.to_string())
        );
        let row = db.payment_settings().await.unwrap();
        assert_eq!(row.qr_filename, Some("qr2.jpg".to_string()));
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 1);

        // Пустое имя — «файл»; предыдущий файл удалён.
        set_qr(&config, &db, "   ", "image/png", b"x").await.unwrap().unwrap();
        let row = db.payment_settings().await.unwrap();
        assert_eq!(row.qr_filename, Some("файл".to_string()));
        assert!(!storage::path(&config.uploads_dir, &second_path).exists());
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 1);

        // Удаление: строка обнулена, файл снят, телефон сохранён.
        assert_eq!(
            remove_qr(&config, &db).await.unwrap(),
            PaymentDetails { phone: phone.clone(), qr_url: None }
        );
        let row = db.payment_settings().await.unwrap();
        assert_eq!(row.qr_path, None);
        assert_eq!(row.qr_filename, None);
        assert_eq!(row.qr_mime, None);
        assert_eq!(row.qr_size, None);
        assert_eq!(row.phone, phone);
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 0);
        // Повторное удаление идемпотентно.
        assert_eq!(
            remove_qr(&config, &db).await.unwrap(),
            PaymentDetails { phone: phone, qr_url: None }
        );

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn banner_invoice_details_receipts() {
        let (db, path) = open("banner").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let empty_details = PaymentDetails { phone: None, qr_url: None };

        // Счетов нет.
        assert_eq!(
            banner(&db, ivan.id).await.unwrap(),
            PaymentsBanner { payment: None, details: empty_details.clone(), receipt_sent: false }
        );
        // Несуществующий ученик — та же пустая форма, отказа нет: права у маршрута.
        assert_eq!(
            banner(&db, 999).await.unwrap(),
            PaymentsBanner { payment: None, details: empty_details.clone(), receipt_sent: false }
        );
        // Неоплаченный счёт попадает в баннер, чека нет.
        let p1 = invoice(&db, ivan.id, false).await;
        let first = banner(&db, ivan.id).await.unwrap();
        assert_eq!(first.payment, Some(p1.clone()));
        assert!(!first.receipt_sent);
        // Чек есть — «отправлен»; второй чек ничего не ломает.
        db.add_receipt(
            p1.id,
            "rand1",
            "check.png",
            "image/png",
            2048,
            ReceiptRole::Student,
            ivan.user_id,
            Utc::now(),
        )
        .await
        .unwrap();
        assert!(banner(&db, ivan.id).await.unwrap().receipt_sent);
        db.add_receipt(
            p1.id,
            "rand2",
            "check2.png",
            "image/png",
            1024,
            ReceiptRole::Parent,
            ivan.user_id,
            Utc::now(),
        )
        .await
        .unwrap();
        assert!(banner(&db, ivan.id).await.unwrap().receipt_sent);
        // Оплата: неоплаченных нет, баннер пуст, хотя чеки у счёта остались.
        db.update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await
            .unwrap();
        let paid_banner = banner(&db, ivan.id).await.unwrap();
        assert_eq!(paid_banner.payment, None);
        assert!(!paid_banner.receipt_sent);
        // Новый неоплаченный счёт: чеки p1 не считаются.
        let p2 = invoice(&db, ivan.id, false).await;
        let second = banner(&db, ivan.id).await.unwrap();
        assert_eq!(second.payment, Some(p2.clone()));
        assert!(!second.receipt_sent);
        db.add_receipt(
            p2.id,
            "rand3",
            "check3.png",
            "image/png",
            512,
            ReceiptRole::Student,
            ivan.user_id,
            Utc::now(),
        )
        .await
        .unwrap();
        assert!(banner(&db, ivan.id).await.unwrap().receipt_sent);
        // Реквизиты проходят в баннер как есть.
        db.set_payment_phone(Some("+7 999 000-00-00")).await.unwrap();
        db.set_payment_qr("rand", "qr.png", "image/png", 10).await.unwrap();
        assert_eq!(
            banner(&db, ivan.id).await.unwrap().details,
            PaymentDetails { phone: Some("+7 999 000-00-00".to_string()), qr_url: Some(QR_URL) }
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn create_per_lesson_invoice() {
        let (db, path) = open("create-per-lesson").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;

        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let (l1, l2) = (ls[0].id, ls[1].id);
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let Booking::Added(group) = db
            .add_lessons(Who::Group(python.id), &[nov(4)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let gl = group[0].id;

        // Счёт за урок: поля как переданы, due клиентский, оплаты нет.
        let p = create(&config, &db, ivan.id, None, Some(l1), 1, 1500, due())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(p.student_id, ivan.id);
        assert_eq!(p.series_id, None);
        assert_eq!(p.lesson_id, Some(l1));
        assert_eq!(p.lessons, 1);
        assert_eq!(p.amount, 1500);
        assert_eq!(p.due, due());
        assert!(!p.paid);
        assert_eq!(p.paid_at, None);
        assert_eq!(db.payment_for_lesson(ivan.id, l1).await.unwrap(), Some(p.clone()));
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(1));
        // Создание не списывает: журнал пишется только при оплате.
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap(), None);

        // Групповой урок: счёт на одного участника, второму не создаётся.
        let gp = create(&config, &db, ivan.id, None, Some(gl), 1, 1500, due())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(gp.lesson_id, Some(gl));
        assert_eq!(db.payment_for_lesson(maria.id, gl).await.unwrap(), None);
        let mp = create(&config, &db, maria.id, None, Some(gl), 1, 1500, due())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.payment_for_lesson(maria.id, gl).await.unwrap(), Some(mp));
        assert_eq!(db.payment_for_lesson(ivan.id, gl).await.unwrap(), Some(gp));

        // Нулевая сумма допустима, как у пакетного счёта.
        let zero = create(&config, &db, ivan.id, None, Some(l2), 1, 0, due())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(zero.amount, 0);
        // Пакетный счёт по-прежнему без урока.
        let pack = create(&config, &db, ivan.id, None, None, 4, 6000, due())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pack.lesson_id, None);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn create_per_lesson_refusals() {
        let (db, path) = open("create-per-lesson-bad").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;

        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let (l1, l2) = (ls[0].id, ls[1].id);
        db.cancel_lesson(l2).await.unwrap();
        let Booking::Added(mls) = db
            .add_lessons(Who::Student(maria.id), &[nov(5)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let ml = mls[0].id;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, maria.id).await.unwrap();
        let Booking::Added(group) = db
            .add_lessons(Who::Group(python.id), &[nov(6)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let gl = group[0].id;

        // Число занятий у счёта за урок всегда 1: 0, отрицательное и больше одного.
        for lessons in [0, -1, 2, 4] {
            assert_eq!(
                create(&config, &db, ivan.id, None, Some(l1), lessons, 100, due())
                    .await
                    .unwrap()
                    .unwrap_err(),
                Refusal::Invalid(BAD_LESSONS.to_string())
            );
        }
        // Урока нет и урок отменён.
        assert_eq!(
            create(&config, &db, ivan.id, None, Some(999), 1, 100, due())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(LESSON_GONE)
        );
        assert_eq!(
            create(&config, &db, ivan.id, None, Some(l2), 1, 100, due())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Locked(LESSON_CANCELLED)
        );
        // Чужой личный урок и чужой групповой: ученик не получатель.
        assert_eq!(
            create(&config, &db, ivan.id, None, Some(ml), 1, 100, due())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(LESSON_FOREIGN.to_string())
        );
        assert_eq!(
            create(&config, &db, ivan.id, None, Some(gl), 1, 100, due())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(LESSON_FOREIGN.to_string())
        );
        // Проверка суммы работает и со счётом за урок.
        assert_eq!(
            create(&config, &db, ivan.id, None, Some(l1), 1, -1, due())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::Invalid(BAD_AMOUNT.to_string())
        );
        // Ни один отказ ничего не записал.
        assert!(db.payments_for_student(ivan.id).await.unwrap().is_empty());
        assert!(db.payments_for_student(maria.id).await.unwrap().is_empty());
        // Неактивный ученик отсекается первой проверкой.
        db.deactivate_student(ivan.user_id).await.unwrap();
        assert_eq!(
            create(&config, &db, ivan.id, None, Some(l1), 1, 100, due())
                .await
                .unwrap()
                .unwrap_err(),
            Refusal::NotFound(STUDENT_GONE)
        );

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn update_per_lesson_paid_consumes_once() {
        let (db, path) = open("update-per-lesson").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let (l1, l2) = (ls[0].id, ls[1].id);
        let p = create(&config, &db, ivan.id, None, Some(l1), 1, 1500, due())
            .await
            .unwrap()
            .unwrap();

        // Правка неоплаченного счёта журнал не трогает.
        update(&config, &db, p.id, &PaymentPatch { amount: Some(1600), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap(), None);

        // Оплата: одна строка paid/−1, остаток 0, FIFO больше не видит счёт.
        let paid = update(&config, &db, p.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert!(paid.paid);
        assert!(paid.paid_at.is_some());
        let c = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert_eq!(c.payment_id, p.id);
        assert_eq!(c.lesson_id, Some(l1));
        assert_eq!(c.student_id, ivan.id);
        assert_eq!(c.delta, -1);
        assert_eq!(c.reason, ConsumptionReason::Paid);
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(0));
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap(), None);

        // Повторная оплата вторую строку не создаёт, created_at не меняется.
        update(&config, &db, p.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap(), c);
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);

        // Правка суммы у оплаченного счёта строку не дублирует.
        update(&config, &db, p.id, &PaymentPatch { amount: Some(1700), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap(), c);
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);

        // Снятие оплаты строку не убирает; остаток считается независимо от paid.
        let unpaid = update(&config, &db, p.id, &PaymentPatch { paid: Some(false), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert!(!unpaid.paid);
        assert_eq!(unpaid.paid_at, None);
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap(), c);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(0));

        // Повторная оплата сохраняет первую строку.
        update(&config, &db, p.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap(), c);
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);

        // Прямой путь через базу не списывает: списание — только в сервисе.
        let p2 = db.add_payment(ivan.id, None, Some(l2), 1, 1500, due(), Utc::now()).await.unwrap();
        db.update_payment(p2.id, &PaymentPatch { paid: Some(true), ..Default::default() }, Utc::now())
            .await
            .unwrap();
        assert_eq!(db.consumption_for_lesson(l2, ivan.id).await.unwrap(), None);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn update_package_invoice_writes_no_row() {
        let (db, path) = open("update-package").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let pack = create(&config, &db, ivan.id, None, None, 4, 6000, due())
            .await
            .unwrap()
            .unwrap();

        // Пакетный счёт оплачивается без строк журнала.
        update(&config, &db, pack.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert!(db.consumptions_for_student(ivan.id).await.unwrap().is_empty());
        assert_eq!(db.payment_balance(pack.id).await.unwrap(), Some(4));
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().unwrap().id, pack.id);
        // Снятие оплаты тоже ничего не пишет.
        update(&config, &db, pack.id, &PaymentPatch { paid: Some(false), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert!(db.consumptions_for_student(ivan.id).await.unwrap().is_empty());

        // Пара (урок, ученик) уже занята строкой pending: второй строки не будет.
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let l1 = ls[0].id;
        update(&config, &db, pack.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert!(
            db.insert_consumption(
                pack.id,
                Some(l1),
                ivan.id,
                0,
                ConsumptionReason::Pending,
                Utc::now()
            )
            .await
            .unwrap()
        );
        let per = create(&config, &db, ivan.id, None, Some(l1), 1, 1500, due())
            .await
            .unwrap()
            .unwrap();
        let paid = update(&config, &db, per.id, &PaymentPatch { paid: Some(true), ..Default::default() })
            .await
            .unwrap()
            .unwrap();
        assert!(paid.paid);
        // Отказа нет, но строка пары осталась прежней — pending от пакетного счёта.
        let row = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert_eq!(row.reason, ConsumptionReason::Pending);
        assert_eq!(row.delta, 0);
        assert_eq!(row.payment_id, pack.id);
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);
        // Второй строки нет — остаток счёта за урок не списан.
        assert_eq!(db.payment_balance(per.id).await.unwrap(), Some(1));

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn manual_adjust_guards_and_balance() {
        let (db, path) = open("manual").await;
        let config = config();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let p = invoice(&db, ivan.id, true).await;

        // Минус одно занятие: ручная строка, урока нет, время без долей секунды.
        let row = manual(&config, &db, ivan.id, p.id, -1).await.unwrap().unwrap();
        assert_eq!(row.payment_id, p.id);
        assert_eq!(row.student_id, ivan.id);
        assert_eq!(row.delta, -1);
        assert_eq!(row.reason, ConsumptionReason::Manual);
        assert_eq!(row.lesson_id, None);
        assert_eq!(row.lesson_start, None);
        assert_eq!(row.created_at.timestamp_subsec_nanos(), 0);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(3));

        // Возврат занятия: строка +1, ручные строки без урока сосуществуют.
        let row = manual(&config, &db, ivan.id, p.id, 1).await.unwrap().unwrap();
        assert_eq!(row.delta, 1);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(4));
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 2);

        // Дельта не ±1 — отказ до записи в базу.
        for delta in [0, 2, -2] {
            assert_eq!(
                manual(&config, &db, ivan.id, p.id, delta).await.unwrap().unwrap_err(),
                Refusal::Invalid(BAD_DELTA.to_string())
            );
        }

        // Счёта нет и чужой счёт выглядят одинаково; чужой остаток не тронут.
        assert_eq!(
            manual(&config, &db, ivan.id, 999, -1).await.unwrap().unwrap_err(),
            Refusal::NotFound(PAYMENT_GONE)
        );
        let mp = invoice(&db, maria.id, true).await;
        assert_eq!(
            manual(&config, &db, ivan.id, mp.id, -1).await.unwrap().unwrap_err(),
            Refusal::NotFound(PAYMENT_GONE)
        );
        assert_eq!(db.payment_balance(mp.id).await.unwrap(), Some(4));

        // Неоплаченный счёт: проверка оплаты срабатывает раньше остатка.
        let pu = invoice(&db, ivan.id, false).await;
        for delta in [-1, 1] {
            assert_eq!(
                manual(&config, &db, ivan.id, pu.id, delta).await.unwrap().unwrap_err(),
                Refusal::Locked(PAYMENT_UNPAID)
            );
        }

        // Остаток 0: списывать нечего; возврат снова разрешён.
        for _ in 0..4 {
            manual(&config, &db, ivan.id, p.id, -1).await.unwrap().unwrap();
        }
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(0));
        assert_eq!(
            manual(&config, &db, ivan.id, p.id, -1).await.unwrap().unwrap_err(),
            Refusal::Invalid(BALANCE_EMPTY.to_string())
        );
        assert!(manual(&config, &db, ivan.id, p.id, 1).await.unwrap().is_ok());
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(1));

        // Остаток равен числу занятий: возвращать нечего.
        for _ in 0..3 {
            manual(&config, &db, ivan.id, p.id, 1).await.unwrap().unwrap();
        }
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(4));
        assert_eq!(
            manual(&config, &db, ivan.id, p.id, 1).await.unwrap().unwrap_err(),
            Refusal::Invalid(BALANCE_FULL.to_string())
        );

        // Отказы ничего не записали: 2 + 4 + 1 + 3 строки.
        assert_eq!(db.consumptions_for_student(ivan.id).await.unwrap().len(), 10);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_consume_repicks_fifo() {
        let (db, path) = open("resolve-consume").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let (l1, l2) = (ls[0].id, ls[1].id);
        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();
        let p1 = invoice(&db, ivan.id, true).await;

        // Очередь: пропуск без предупреждения по первому уроку.
        assert!(
            db.insert_consumption(p1.id, Some(l1), ivan.id, 0, ConsumptionReason::Pending, t0)
                .await
                .unwrap()
        );
        let r1 = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();

        // Есть остаток: строка становится списанием, счёт — по FIFO, время — время очереди.
        let row = resolve(&db, r1.id, Resolution::Consume).await.unwrap().unwrap();
        assert_eq!(row.reason, ConsumptionReason::AbsenceBurn);
        assert_eq!(row.delta, -1);
        assert_eq!(row.payment_id, p1.id);
        assert_eq!(row.lesson_id, Some(l1));
        assert_eq!(row.lesson_start, Some(nov(3).start));
        assert_eq!(row.created_at, t0);
        assert_eq!(db.payment_balance(p1.id).await.unwrap(), Some(3));
        assert!(pending(&db, ivan.id).await.unwrap().is_empty());

        // Второй пропуск ждёт счёта p1, но к моменту решения p1 исчерпан.
        assert!(
            db.insert_consumption(
                p1.id,
                Some(l2),
                ivan.id,
                0,
                ConsumptionReason::Pending,
                t0 + TimeDelta::hours(1)
            )
            .await
            .unwrap()
        );
        let r2 = db.consumption_for_lesson(l2, ivan.id).await.unwrap().unwrap();
        for _ in 0..3 {
            db.add_manual_consumption(p1.id, ivan.id, -1, t0).await.unwrap();
        }
        assert_eq!(db.payment_balance(p1.id).await.unwrap(), Some(0));
        assert!(db.fifo_payment(ivan.id).await.unwrap().is_none());
        let p2 = invoice(&db, ivan.id, true).await;

        // Списание перевыбирает FIFO на момент решения: строка уходит на p2.
        let row = resolve(&db, r2.id, Resolution::Consume).await.unwrap().unwrap();
        assert_eq!(row.payment_id, p2.id);
        assert_eq!(row.reason, ConsumptionReason::AbsenceBurn);
        assert_eq!(row.delta, -1);
        assert_eq!(row.lesson_id, Some(l2));
        assert_eq!(row.lesson_start, Some(nov(10).start));
        assert_eq!(row.created_at, t0 + TimeDelta::hours(1));
        assert_eq!(db.payment_balance(p1.id).await.unwrap(), Some(0));
        assert_eq!(db.payment_balance(p2.id).await.unwrap(), Some(3));

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_consume_no_balance() {
        let (db, path) = open("resolve-empty").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let l1 = ls[0].id;
        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();
        let p = invoice(&db, ivan.id, true).await;
        assert!(
            db.insert_consumption(p.id, Some(l1), ivan.id, 0, ConsumptionReason::Pending, t0)
                .await
                .unwrap()
        );
        let r = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();

        // Остатка нет — отказ, строка остаётся в очереди.
        for _ in 0..4 {
            db.add_manual_consumption(p.id, ivan.id, -1, t0).await.unwrap();
        }
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(0));
        assert!(db.fifo_payment(ivan.id).await.unwrap().is_none());
        assert_eq!(
            resolve(&db, r.id, Resolution::Consume).await.unwrap().unwrap_err(),
            Refusal::Locked(NO_BALANCE)
        );
        let kept = db.consumption_by_id(r.id).await.unwrap().unwrap();
        assert_eq!(kept.reason, ConsumptionReason::Pending);
        assert_eq!(kept.delta, 0);
        assert_eq!(kept.payment_id, p.id);
        assert_eq!(kept.created_at, t0);
        assert_eq!(pending(&db, ivan.id).await.unwrap().len(), 1);

        // Неоплаченный счёт не помогает: FIFO смотрит только оплаченные.
        let p2 = invoice(&db, ivan.id, false).await;
        assert_eq!(
            resolve(&db, r.id, Resolution::Consume).await.unwrap().unwrap_err(),
            Refusal::Locked(NO_BALANCE)
        );

        // Оплатили — решение проходит на оплаченный счёт.
        db.update_payment(
            p2.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            Utc::now(),
        )
        .await
        .unwrap();
        let row = resolve(&db, r.id, Resolution::Consume).await.unwrap().unwrap();
        assert_eq!(row.payment_id, p2.id);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(0));
        assert_eq!(db.payment_balance(p2.id).await.unwrap(), Some(3));
        assert!(pending(&db, ivan.id).await.unwrap().is_empty());

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_forgive_keeps_balance() {
        let (db, path) = open("resolve-forgive").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let l1 = ls[0].id;
        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();
        let p = invoice(&db, ivan.id, true).await;
        assert!(
            db.insert_consumption(p.id, Some(l1), ivan.id, 0, ConsumptionReason::Pending, t0)
                .await
                .unwrap()
        );
        let r = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();

        // Прощение: та же строка, счёт и время очереди не меняются, остаток цел.
        let row = resolve(&db, r.id, Resolution::Forgive).await.unwrap().unwrap();
        assert_eq!(row.reason, ConsumptionReason::Forgiven);
        assert_eq!(row.delta, 0);
        assert_eq!(row.payment_id, p.id);
        assert_eq!(row.lesson_id, Some(l1));
        assert_eq!(row.lesson_start, Some(nov(3).start));
        assert_eq!(row.created_at, t0);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(4));
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().unwrap().id, p.id);
        assert!(pending(&db, ivan.id).await.unwrap().is_empty());
        let rows = history(&db, ivan.id).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].reason, ConsumptionReason::Forgiven);
        assert!(rows[0].lesson_start.is_some());

        // Повторное решение отклоняется, строка и остаток не меняются.
        let forgiven = db.consumption_by_id(r.id).await.unwrap().unwrap();
        assert_eq!(
            resolve(&db, r.id, Resolution::Forgive).await.unwrap().unwrap_err(),
            Refusal::Locked(NOT_PENDING)
        );
        assert_eq!(
            resolve(&db, r.id, Resolution::Consume).await.unwrap().unwrap_err(),
            Refusal::Locked(NOT_PENDING)
        );
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(4));
        assert_eq!(db.consumption_by_id(r.id).await.unwrap().unwrap(), forgiven);

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_non_pending_and_missing() {
        let (db, path) = open("resolve-bad").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let (l1, _l2) = (ls[0].id, ls[1].id);
        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();
        let p = invoice(&db, ivan.id, true).await;

        // Строки нет.
        for decision in [Resolution::Consume, Resolution::Forgive] {
            assert_eq!(
                resolve(&db, 999, decision).await.unwrap().unwrap_err(),
                Refusal::NotFound(CONSUMPTION_GONE)
            );
        }

        // Автоматическая строка посещения не решается.
        assert!(
            db.insert_consumption(p.id, Some(l1), ivan.id, -1, ConsumptionReason::Attended, t0)
                .await
                .unwrap()
        );
        let ra = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        for decision in [Resolution::Consume, Resolution::Forgive] {
            assert_eq!(
                resolve(&db, ra.id, decision).await.unwrap().unwrap_err(),
                Refusal::Locked(NOT_PENDING)
            );
        }
        let kept = db.consumption_by_id(ra.id).await.unwrap().unwrap();
        assert_eq!(kept.reason, ConsumptionReason::Attended);
        assert_eq!(kept.delta, -1);
        assert_eq!(kept.payment_id, p.id);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(3));

        // Ручная строка — тоже не пропуск.
        let rm = db.add_manual_consumption(p.id, ivan.id, 1, t0).await.unwrap();
        for decision in [Resolution::Consume, Resolution::Forgive] {
            assert_eq!(
                resolve(&db, rm.id, decision).await.unwrap().unwrap_err(),
                Refusal::Locked(NOT_PENDING)
            );
        }
        let kept = db.consumption_by_id(rm.id).await.unwrap().unwrap();
        assert_eq!(kept.reason, ConsumptionReason::Manual);
        assert_eq!(kept.delta, 1);
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(4));

        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn resolution_json_strings() {
        // Контракт тела запроса slice 7: строки только строчными.
        assert_eq!(serde_json::to_string(&Resolution::Consume).unwrap(), "\"consume\"");
        assert_eq!(serde_json::to_string(&Resolution::Forgive).unwrap(), "\"forgive\"");
        assert_eq!(
            serde_json::from_str::<Resolution>("\"consume\"").unwrap(),
            Resolution::Consume
        );
        assert_eq!(
            serde_json::from_str::<Resolution>("\"forgive\"").unwrap(),
            Resolution::Forgive
        );
        assert!(serde_json::from_str::<Resolution>("\"burn\"").is_err());
        assert!(serde_json::from_str::<Resolution>("\"Consume\"").is_err());
        assert!(serde_json::from_str::<Resolution>("\"\"").is_err());
    }

    #[tokio::test]
    async fn history_and_pending_assembly() {
        let (db, path) = open("ledger-lists").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let (l1, l2) = (ls[0].id, ls[1].id);
        let Booking::Added(gls) = db
            .add_lessons(Who::Group(python.id), &[nov(4)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        let gl = gls[0].id;
        let p = invoice(&db, ivan.id, true).await;
        let t0 = Utc.with_ymd_and_hms(2026, 11, 20, 12, 0, 0).unwrap();

        // Пусто: ученик без строк журнала и неизвестный id — пустые списки, без отказа.
        assert!(history(&db, ivan.id).await.unwrap().is_empty());
        assert!(pending(&db, ivan.id).await.unwrap().is_empty());
        assert!(history(&db, 999).await.unwrap().is_empty());
        assert!(pending(&db, 999).await.unwrap().is_empty());

        // Две pending-строки: личный урок и урок группы.
        assert!(
            db.insert_consumption(p.id, Some(l1), ivan.id, 0, ConsumptionReason::Pending, t0)
                .await
                .unwrap()
        );
        assert!(
            db.insert_consumption(
                p.id,
                Some(gl),
                ivan.id,
                0,
                ConsumptionReason::Pending,
                t0 + TimeDelta::hours(1)
            )
            .await
            .unwrap()
        );
        let r1 = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        let r2 = db.consumption_for_lesson(gl, ivan.id).await.unwrap().unwrap();

        // Очередь: новые сверху, с именем ученика и названием урока.
        let queue = pending(&db, ivan.id).await.unwrap();
        assert_eq!(queue.iter().map(|q| q.id).collect::<Vec<_>>(), vec![r2.id, r1.id]);
        assert_eq!(queue[0].student_id, ivan.id);
        assert_eq!(queue[0].student_name, "Иван");
        assert_eq!(queue[0].lesson_id, gl);
        assert_eq!(queue[0].lesson_title, "👥 Python");
        assert_eq!(queue[0].lesson_start, nov(4).start);
        assert_eq!(queue[0].created_at, t0 + TimeDelta::hours(1));
        assert_eq!(queue[1].lesson_title, "Иван");
        assert_eq!(queue[1].lesson_start, nov(3).start);
        assert_eq!(queue[1].created_at, t0);

        // История включает pending-строки.
        let rows = history(&db, ivan.id).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), vec![r2.id, r1.id]);
        assert_eq!(
            rows.iter().map(|r| r.reason).collect::<Vec<_>>(),
            vec![ConsumptionReason::Pending, ConsumptionReason::Pending]
        );
        assert!(rows.iter().all(|r| r.lesson_start.is_some()));

        // Решения: «простить» и «списать» убирают очередь.
        resolve(&db, r2.id, Resolution::Forgive).await.unwrap().unwrap();
        resolve(&db, r1.id, Resolution::Consume).await.unwrap().unwrap();
        assert!(pending(&db, ivan.id).await.unwrap().is_empty());

        // Ещё автоматическая строка и ручная правка.
        assert!(
            db.insert_consumption(
                p.id,
                Some(l2),
                ivan.id,
                -1,
                ConsumptionReason::Attended,
                t0 + TimeDelta::hours(2)
            )
            .await
            .unwrap()
        );
        let ra = db.consumption_for_lesson(l2, ivan.id).await.unwrap().unwrap();
        let rm = db.add_manual_consumption(p.id, ivan.id, 1, t0 + TimeDelta::hours(3)).await.unwrap();

        // Новые сверху по времени, при равенстве — по id; у ручной строки урока нет.
        let rows = history(&db, ivan.id).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            vec![rm.id, ra.id, r2.id, r1.id]
        );
        assert_eq!(
            rows.iter().map(|r| r.reason).collect::<Vec<_>>(),
            vec![
                ConsumptionReason::Manual,
                ConsumptionReason::Attended,
                ConsumptionReason::Forgiven,
                ConsumptionReason::AbsenceBurn,
            ]
        );
        assert_eq!(rows.iter().map(|r| r.delta).collect::<Vec<_>>(), vec![1, -1, 0, -1]);
        assert_eq!(
            rows.iter().map(|r| r.lesson_start).collect::<Vec<_>>(),
            vec![None, Some(nov(10).start), Some(nov(4).start), Some(nov(3).start)]
        );
        assert!(rows.iter().all(|r| r.payment_id == p.id));
        assert_eq!(
            rows.iter().map(|r| r.created_at).collect::<Vec<_>>(),
            vec![
                t0 + TimeDelta::hours(3),
                t0 + TimeDelta::hours(2),
                t0 + TimeDelta::hours(1),
                t0,
            ]
        );

        // 4 занятия − пропуск − посещение + ручная правка.
        assert_eq!(db.payment_balance(p.id).await.unwrap(), Some(3));

        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_stores_and_notifies() {
        let (db, path) = open("receipt-upload").await;
        let config = Config {
            webapp_url: Some(url::Url::parse("https://app.example.ru/").unwrap()),
            ..uploads_config("receipt-upload")
        };
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, false).await;

        let r = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "  чек.png  ",
            "image/png",
            b"receipt-one",
        )
        .await
        .unwrap()
        .unwrap();
        // Строка — точная копия того, что вернул INSERT; имя обрезано, диск — 32 символа.
        assert_eq!(r.payment_id, p.id);
        assert_eq!(r.filename, "чек.png");
        assert_eq!(r.mime, "image/png");
        assert_eq!(r.size, "receipt-one".len() as i64);
        assert_eq!(r.uploader_role, ReceiptRole::Student);
        assert_eq!(r.uploader_id, ivan.user_id);
        assert_eq!(r.path.len(), 32);
        assert_eq!(r.created_at.timestamp_subsec_nanos(), 0);
        assert_eq!(
            std::fs::read(storage::path(&config.uploads_dir, &r.path)).unwrap(),
            b"receipt-one"
        );
        assert_eq!(db.receipt_by_id(r.id).await.unwrap(), Some(r.clone()));
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 1);
        assert_eq!(db.receipts_for_payment(p.id).await.unwrap(), vec![r.clone()]);
        // Загрузка не отмечает счёт оплаченным.
        assert!(!db.payment_by_id(p.id).await.unwrap().unwrap().paid);

        // Репетитору — ровно одно сообщение; кнопка ведёт на оплаты ученика без двойного «/».
        assert_eq!(
            testing::sent(&log),
            vec![(
                config.id,
                "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил ученик)".to_string(),
            )]
        );
        let sent_log = log.lock().unwrap();
        let button = &sent_log[0]["reply_markup"]["inline_keyboard"][0][0];
        assert_eq!(button["text"], "🧾 Открыть оплаты");
        // Сериализатор `url::Url` всегда вставляет корневой «/» перед «#»; лишнего
        // «//#» нет — хвостовой слэш базы обрезан (как в `test_button`).
        assert_eq!(
            button["web_app"]["url"],
            format!("https://app.example.ru/#/students/{}/payments", ivan.id)
        );
        drop(sent_log);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_pdf_parent_and_second() {
        let (db, path) = open("receipt-pdf").await;
        // WEBAPP_URL не задан: уведомление уходит текстом, без кнопки.
        let config = uploads_config("receipt-pdf");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let olga = testing::parent(&db, 10, "Ольга").await;
        let p = invoice(&db, ivan.id, false).await;

        // Родитель не привязан к ученику: привязку проверяет маршрут (slice 7),
        // сервис доверяет уже разрешённому ученику — эта проверка пинит границу.
        let r1 = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Parent,
            olga.user_id,
            "check.pdf",
            "application/pdf",
            b"%PDF-receipt",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(r1.uploader_role, ReceiptRole::Parent);
        assert_eq!(r1.uploader_id, olga.user_id);
        assert_eq!(r1.mime, "application/pdf");
        assert_eq!(
            std::fs::read(storage::path(&config.uploads_dir, &r1.path)).unwrap(),
            b"%PDF-receipt"
        );

        // Второй чек на тот же счёт разрешён.
        let r2 = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "check2.png",
            "image/png",
            b"second-receipt",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 2);
        assert_eq!(
            db.receipts_for_payment(p.id)
                .await
                .unwrap()
                .iter()
                .map(|r| r.id)
                .collect::<Vec<_>>(),
            vec![r2.id, r1.id]
        );
        assert!(storage::path(&config.uploads_dir, &r1.path).exists());
        assert!(storage::path(&config.uploads_dir, &r2.path).exists());
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 2);

        // По сообщению на загрузку, в порядке загрузок.
        assert_eq!(
            testing::sent(&log),
            vec![
                (
                    config.id,
                    "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил родитель)"
                        .to_string(),
                ),
                (
                    config.id,
                    "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил ученик)"
                        .to_string(),
                ),
            ]
        );
        assert!(!db.payment_by_id(p.id).await.unwrap().unwrap().paid);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_mime_guards() {
        let (db, path) = open("receipt-mime").await;
        let config = uploads_config("receipt-mime");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, false).await;

        // Whitelist storage шире чека: office/zip/txt/rtf и прочее не подходят.
        for mime in [
            "application/msword",
            "application/zip",
            "text/plain",
            "application/rtf",
            "text/html",
            "application/octet-stream",
            "",
        ] {
            let refusal = upload_receipt(
                &bot,
                &config,
                &db,
                &ivan,
                p.id,
                ReceiptRole::Student,
                ivan.user_id,
                "file.bin",
                mime,
                b"x",
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(refusal, Refusal::Invalid(storage::BAD_TYPE.to_string()), "mime {mime}");
        }
        // Отказы не пишут ни строки, ни файла, ни сообщения.
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 0);
        assert!(!config.uploads_dir.exists());
        assert!(testing::sent(&log).is_empty());

        // Проверка без учёта регистра и с параметрами; в базе — исходная строка.
        let jpeg = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "photo.jpg",
            "IMAGE/JPEG",
            b"jpeg",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(jpeg.mime, "IMAGE/JPEG");
        let pdf = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "scan.pdf",
            "application/pdf; charset=binary",
            b"pdf",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(pdf.mime, "application/pdf; charset=binary");
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 2);
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 2);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_ownership() {
        let (db, path) = open("receipt-own").await;
        let config = uploads_config("receipt-own");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let p = invoice(&db, maria.id, false).await;

        // Отсутствующий и чужой счёт — один и тот же отказ: чужие id не раскрываем.
        for payment_id in [999, p.id] {
            let refusal = upload_receipt(
                &bot,
                &config,
                &db,
                &ivan,
                payment_id,
                ReceiptRole::Student,
                ivan.user_id,
                "c.png",
                "image/png",
                b"x",
            )
            .await
            .unwrap()
            .unwrap_err();
            assert_eq!(refusal, Refusal::NotFound(PAYMENT_GONE));
        }
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 0);
        assert!(!config.uploads_dir.exists());
        assert!(testing::sent(&log).is_empty());

        // Принадлежность проверяется раньше типа: чужой счёт с плохим mime — не BAD_TYPE.
        let refusal = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "c.html",
            "text/html",
            b"x",
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(refusal, Refusal::NotFound(PAYMENT_GONE));

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_paid_state() {
        let (db, path) = open("receipt-paid").await;
        let config = uploads_config("receipt-paid");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, false).await;

        // Неоплаченный счёт: загрузка проходит и счёт не оплачивает.
        upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "one.png",
            "image/png",
            b"one",
        )
        .await
        .unwrap()
        .unwrap();
        let after = db.payment_by_id(p.id).await.unwrap().unwrap();
        assert!(!after.paid);
        assert_eq!(after.paid_at, None);

        // Оплаченный счёт: загрузка разрешена, переход не трогается.
        db.update_payment(
            p.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            Utc::now(),
        )
        .await
        .unwrap();
        let paid_at = db.payment_by_id(p.id).await.unwrap().unwrap().paid_at.unwrap();
        upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "two.png",
            "image/png",
            b"two",
        )
        .await
        .unwrap()
        .unwrap();
        let after = db.payment_by_id(p.id).await.unwrap().unwrap();
        assert!(after.paid);
        assert_eq!(after.paid_at, Some(paid_at));
        // Загрузка не пишет строк журнала.
        assert!(db.consumptions_for_student(ivan.id).await.unwrap().is_empty());
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 2);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_size_and_filename() {
        let (db, path) = open("receipt-size").await;
        let config = uploads_config("receipt-size");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, false).await;

        // Больше 20 МБ — отказ до сохранения.
        let big = vec![0u8; storage::MAX_SIZE + 1];
        let refusal = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "big.png",
            "image/png",
            &big,
        )
        .await
        .unwrap()
        .unwrap_err();
        assert_eq!(refusal, Refusal::Invalid(storage::TOO_BIG.to_string()));
        assert_eq!(db.receipt_count(p.id).await.unwrap(), 0);
        assert!(!config.uploads_dir.exists());
        assert!(testing::sent(&log).is_empty());
        drop(big);

        // Пустое имя заменяется на «файл».
        let r = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "   ",
            "image/png",
            b"x",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(r.filename, "файл");
        assert!(storage::path(&config.uploads_dir, &r.path).exists());
        assert_eq!(r.size, 1);

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_remove_deletes_files() {
        let (db, path) = open("receipt-remove").await;
        let config = uploads_config("receipt-remove");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, false).await;

        let r1 = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "one.png",
            "image/png",
            b"one",
        )
        .await
        .unwrap()
        .unwrap();
        let r2 = upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "two.pdf",
            "application/pdf",
            b"two",
        )
        .await
        .unwrap()
        .unwrap();
        assert!(storage::path(&config.uploads_dir, &r1.path).exists());
        assert!(storage::path(&config.uploads_dir, &r2.path).exists());

        // Уже удалённый файл уборку не ломает.
        storage::remove(&config.uploads_dir, &r1.path).await.unwrap();
        assert_eq!(remove(&config, &db, p.id).await.unwrap(), Ok(()));
        assert!(!storage::path(&config.uploads_dir, &r2.path).exists());
        assert_eq!(std::fs::read_dir(&config.uploads_dir).unwrap().count(), 0);
        // Строки удаляет транзакция базы, файлы — сервис.
        assert!(db.payment_by_id(p.id).await.unwrap().is_none());
        assert!(db.receipts_for_payment(p.id).await.unwrap().is_empty());

        assert_eq!(
            remove(&config, &db, p.id).await.unwrap().unwrap_err(),
            Refusal::NotFound(PAYMENT_GONE)
        );
        // Счёт без чеков удаляется как раньше.
        let p2 = invoice(&db, ivan.id, false).await;
        assert_eq!(remove(&config, &db, p2.id).await.unwrap(), Ok(()));

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipt_upload_no_webapp_no_button() {
        let (db, path) = open("receipt-nowebapp").await;
        // webapp_url пуст (config()): сообщение уходит, кнопки нет.
        let config = uploads_config("receipt-nowebapp");
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = stub_bot(log.clone()).await;
        let ivan = pupil(&db, 1, "Иван").await;
        let p = invoice(&db, ivan.id, false).await;

        upload_receipt(
            &bot,
            &config,
            &db,
            &ivan,
            p.id,
            ReceiptRole::Student,
            ivan.user_id,
            "check.png",
            "image/png",
            b"check",
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![(
                config.id,
                "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил ученик)".to_string(),
            )]
        );
        assert!(log.lock().unwrap()[0].get("reply_markup").is_none());

        let _ = std::fs::remove_dir_all(&config.uploads_dir);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn receipt_role_json_strings() {
        // JSON-строки роли: их отдаёт `ReceiptDto` (slice 7) и повторяет webapp.
        assert_eq!(serde_json::to_string(&ReceiptRole::Student).unwrap(), "\"student\"");
        assert_eq!(serde_json::to_string(&ReceiptRole::Parent).unwrap(), "\"parent\"");
        assert_eq!(
            serde_json::from_str::<ReceiptRole>("\"student\"").unwrap(),
            ReceiptRole::Student
        );
        assert_eq!(
            serde_json::from_str::<ReceiptRole>("\"parent\"").unwrap(),
            ReceiptRole::Parent
        );
        // Только нижний регистр и только две роли.
        assert!(serde_json::from_str::<ReceiptRole>("\"tutor\"").is_err());
        assert!(serde_json::from_str::<ReceiptRole>("\"Student\"").is_err());
        assert!(serde_json::from_str::<ReceiptRole>("\"\"").is_err());
    }
}