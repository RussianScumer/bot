//! Репетитор: цена ученика, счета за пакеты занятий и статистика оплат.
use crate::{
    db::{PaymentPatch, StudentPaymentPatch},
    models::{PaymentMode, ReminderRecipient},
    service::{self, Refusal, payments},
    web::{
        auth::Tutor,
        dto::{ConsumptionDto, PaymentDto, PendingItem, SeriesDto},
        error::ApiError,
        extract::{ApiJson, ApiPath, ApiQuery, BAD_REQUEST, double_option, near_date},
    },
};
use axum::{Json, http::StatusCode};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// Тело `PUT /api/students/{id}/price`; `null` стирает цену.
/// Поле обязательно: внешний `Option` отличает «поля нет» (400) от `null`.
#[derive(Deserialize)]
pub struct PriceBody {
    #[serde(default, deserialize_with = "double_option")]
    price: Option<Option<i64>>,
}

#[derive(Serialize)]
pub struct PriceDto {
    price: Option<i64>,
}

/// Тело `PUT /api/students/{id}/payment-settings`: отсутствующие поля не меняются.
/// Строки enum проверяет serde: неверное значение — 400 на границе (`ApiJson`).
#[derive(Deserialize)]
pub struct SettingsBody {
    #[serde(default)]
    individual: Option<PaymentMode>,
    #[serde(default)]
    group: Option<PaymentMode>,
    #[serde(default)]
    recipient: Option<ReminderRecipient>,
}

/// Настройки оплаты ученика; `parent_linked` — привязан активный родитель.
#[derive(Serialize)]
pub struct SettingsDto {
    individual: PaymentMode,
    group: PaymentMode,
    recipient: ReminderRecipient,
    parent_linked: bool,
}

impl From<payments::StudentSettings> for SettingsDto {
    fn from(settings: payments::StudentSettings) -> Self {
        SettingsDto {
            individual: settings.individual,
            group: settings.group,
            recipient: settings.recipient,
            parent_linked: settings.parent_linked,
        }
    }
}

/// Ответ `GET /api/students/{id}/payments`: цена, история, серии для формы,
/// настройки оплаты, журнал списаний и очередь «списать или простить».
#[derive(Serialize)]
pub struct StudentPayments {
    price: Option<i64>,
    payments: Vec<PaymentDto>,
    series: Vec<SeriesDto>,
    settings: SettingsDto,
    consumptions: Vec<ConsumptionDto>,
    pending: Vec<PendingItem>,
}

/// Тело `POST /api/students/{id}/payments`; серия и урок необязательны.
/// `lesson_id` — счёт за один урок (per_lesson): проверки в сервисе (item 5).
#[derive(Deserialize)]
pub struct NewPaymentBody {
    #[serde(default)]
    series_id: Option<i64>,
    #[serde(default)]
    lesson_id: Option<i64>,
    lessons: i64,
    amount: i64,
    due: NaiveDate,
}

/// Тело `PUT /api/payments/{id}`: отсутствующие поля не меняются.
#[derive(Deserialize)]
pub struct PatchBody {
    #[serde(default)]
    paid: Option<bool>,
    #[serde(default)]
    amount: Option<i64>,
    #[serde(default)]
    due: Option<NaiveDate>,
    #[serde(default)]
    lessons: Option<i64>,
}

/// Тело `POST /api/students/{id}/consumptions`: ручная правка ±1 (решение 7).
/// Оба поля обязательны; значение delta проверяет сервис (`BAD_DELTA`), не serde.
#[derive(Deserialize)]
pub struct ManualBody {
    payment_id: i64,
    delta: i64,
}

/// Тело `POST /api/consumptions/{id}/resolve`: решение по пропуску без предупреждения.
/// Строки `consume`/`forgive` разбирает serde (`Resolution`); неизвестная — 400.
#[derive(Deserialize)]
pub struct ResolveBody {
    decision: payments::Resolution,
}

#[derive(Deserialize)]
pub struct StatsQuery {
    month: Option<String>,
}

#[derive(Serialize)]
pub struct StatsDto {
    month: String,
    paid_count: i64,
    paid_amount: i64,
    unpaid_count: i64,
    unpaid_amount: i64,
}

/// Разбирает `YYYY-MM`: год из четырёх цифр, месяц из одной-двух, дата должна
/// существовать. Всё остальное — `None` (роут отвечает 400).
fn parse_month(s: &str) -> Option<(i32, u32)> {
    let (y, m) = s.split_once('-')?;
    if y.len() != 4 || !(1..=2).contains(&m.len()) {
        return None;
    }
    if !y.bytes().chain(m.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = y.parse().ok()?;
    let month: u32 = m.parse().ok()?;
    NaiveDate::from_ymd_opt(year, month, 1)?;
    Some((year, month))
}

pub async fn set_price(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<PriceBody>,
) -> Result<Json<PriceDto>, ApiError> {
    let price = body
        .price
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let price = payments::set_price(&tutor.db, id, price).await??;
    Ok(Json(PriceDto { price }))
}

/// Настройки оплаты ученика. Неактивного тоже касаются (как цена); ученика нет — 404.
pub async fn set_settings(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<SettingsBody>,
) -> Result<Json<SettingsDto>, ApiError> {
    let patch = StudentPaymentPatch {
        individual: body.individual,
        group: body.group,
        recipient: body.recipient,
    };
    let settings = payments::set_student_settings(&tutor.db, id, &patch).await??;
    Ok(Json(settings.into()))
}

pub async fn list(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<StudentPayments>, ApiError> {
    let Some(student) = tutor.db.student_by_id(id).await?.filter(|s| s.active) else {
        return Err(Refusal::NotFound(service::people::STUDENT_GONE).into());
    };
    let history = tutor.db.payments_for_student(student.id).await?;
    let mut payments = Vec::with_capacity(history.len());
    for p in &history {
        payments.push(PaymentDto::load(&tutor.config, &tutor.db, p).await?);
    }
    let series = payments::series(&tutor.config, &tutor.db, student.id).await?;
    let settings = payments::student_settings(&tutor.db, student.id).await??;
    let consumptions = payments::history(&tutor.db, student.id).await?;
    let pending = payments::pending(&tutor.db, student.id).await?;
    Ok(Json(StudentPayments {
        price: student.price,
        payments,
        series: series.into_iter().map(SeriesDto::from).collect(),
        settings: settings.into(),
        consumptions: consumptions.iter().map(|r| ConsumptionDto::new(&tutor.config, r)).collect(),
        pending: pending.iter().map(|r| PendingItem::new(&tutor.config, r)).collect(),
    }))
}

pub async fn create(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<NewPaymentBody>,
) -> Result<Json<PaymentDto>, ApiError> {
    near_date(tutor.config.now().date_naive(), body.due)?;
    let payment = payments::create(
        &tutor.config,
        &tutor.db,
        id,
        body.series_id,
        body.lesson_id,
        body.lessons,
        body.amount,
        body.due,
    )
    .await??;
    Ok(Json(PaymentDto::load(&tutor.config, &tutor.db, &payment).await?))
}

pub async fn update(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<PatchBody>,
) -> Result<Json<PaymentDto>, ApiError> {
    if let Some(due) = body.due {
        near_date(tutor.config.now().date_naive(), due)?;
    }
    let patch = PaymentPatch {
        paid: body.paid,
        amount: body.amount,
        due: body.due,
        lessons: body.lessons,
    };
    let payment = payments::update(&tutor.config, &tutor.db, id, &patch).await??;
    Ok(Json(PaymentDto::load(&tutor.config, &tutor.db, &payment).await?))
}

pub async fn remove(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    payments::remove(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Ручная правка остатка счёта ±1. Проверки (принадлежность, оплата, границы
/// остатка) — в сервисе; ответ — строка журнала в форме истории списаний.
pub async fn adjust(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<ManualBody>,
) -> Result<Json<ConsumptionDto>, ApiError> {
    let row =
        payments::manual(&tutor.config, &tutor.db, id, body.payment_id, body.delta).await??;
    Ok(Json(ConsumptionDto::new(&tutor.config, &row)))
}

/// Решение по pending-строке: «списать» или «простить». Только pending; FIFO при
/// списании выбирается заново в сервисе. Ответ — та же строка журнала после решения.
pub async fn resolve(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<ResolveBody>,
) -> Result<Json<ConsumptionDto>, ApiError> {
    let row = payments::resolve(&tutor.db, id, body.decision).await??;
    Ok(Json(ConsumptionDto::new(&tutor.config, &row)))
}

pub async fn stats(
    tutor: Tutor,
    ApiQuery(query): ApiQuery<StatsQuery>,
) -> Result<Json<StatsDto>, ApiError> {
    let raw = query
        .month
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let (year, month) =
        parse_month(&raw).ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let stats = payments::stats(&tutor.config, &tutor.db, year, month).await??;
    Ok(Json(StatsDto {
        month: format!("{year:04}-{month:02}"),
        paid_count: stats.paid_count,
        paid_amount: stats.paid_amount,
        unpaid_count: stats.unpaid_count,
        unpaid_amount: stats.unpaid_amount,
    }))
}

#[cfg(test)]
mod tests {
    use super::parse_month;
    use crate::{
        db::{Booking, UtcInterval},
        models::{ConsumptionReason, ReceiptRole, ReminderRecipient, Who},
        service::{
            self, now_utc,
            payments::{
                BAD_AMOUNT, BAD_DELTA, BAD_LESSONS, BAD_PRICE, BALANCE_EMPTY, BALANCE_FULL,
                CONSUMPTION_GONE, LESSON_CANCELLED, LESSON_FOREIGN, LESSON_GONE, NO_BALANCE,
                NOT_PENDING, PAYMENT_GONE, PAYMENT_UNPAID, SERIES_GONE,
            },
        },
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, TUTOR_ID, book, iso, student, tomorrow},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::{Datelike, NaiveDate, TimeDelta};
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";

    fn err(text: &str) -> Value {
        json!({ "error": text })
    }

    async fn send(
        app: &testing::TestApp,
        method: Method,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        testing::call(&app.router, method, uri, Some(TUTOR_ID), body).await
    }

    #[tokio::test]
    async fn two_tutors_payments_are_404() {
        let app = testing::app("payments-two-tutors").await;
        let other = testing::second_tutor(&app).await;
        let b = app.state.db.scoped(other);
        let boy = student(&b, 77, "Чужой").await;
        let config_b = app.state.configs.get(&b).await.unwrap();
        let payment = service::payments::create(
            &config_b,
            &b,
            boy.id,
            None,
            None,
            1,
            500,
            now_utc(&config_b).date_naive(),
        )
        .await
        .unwrap()
        .unwrap();

        let uri = format!("/api/students/{}/payments", boy.id);
        let absent = "/api/students/999999/payments";
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            send(&app, Method::GET, absent, None).await
        );
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );

        let update = format!("/api/payments/{}", payment.id);
        assert_eq!(
            send(&app, Method::PUT, &update, Some(json!({"amount": 1}))).await,
            send(&app, Method::PUT, "/api/payments/999999", Some(json!({"amount": 1}))).await
        );
        assert_eq!(
            send(&app, Method::PUT, &update, Some(json!({"amount": 1}))).await.0,
            StatusCode::NOT_FOUND
        );

        let price = format!("/api/students/{}/price", boy.id);
        assert_eq!(
            send(&app, Method::PUT, &price, Some(json!({"price": 100}))).await,
            send(&app, Method::PUT, "/api/students/999999/price", Some(json!({"price": 100})))
                .await
        );
        assert_eq!(
            send(&app, Method::PUT, &price, Some(json!({"price": 100}))).await.0,
            StatusCode::NOT_FOUND
        );

        let (status, body) =
            testing::call(&app.router, Method::GET, &uri, Some(other), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["payments"].as_array().unwrap().iter().any(|p| p["id"] == payment.id),
            "{body}"
        );
    }

    fn due() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()
    }

    /// Серия из двух уроков: завтра и через неделю, в указанный час.
    /// `testing::book` не годится: одиночный урок — не серия.
    async fn two_lessons(app: &testing::TestApp, who: Who, h: u32) -> Vec<i64> {
        let start = tomorrow(&app.state.config, h).and_utc();
        let next = start + TimeDelta::days(7);
        let Booking::Added(lessons) = app
            .state
            .db
            .add_lessons(
                who,
                &[
                    UtcInterval::new(start, start + TimeDelta::hours(1)),
                    UtcInterval::new(next, next + TimeDelta::hours(1)),
                ],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться")
        };
        lessons.iter().map(|l| l.id).collect()
    }

    #[tokio::test]
    async fn price_set_and_clear() {
        let app = testing::app("payments-price").await;
        let ivan = student(&app.state.db, 42, "Иван").await;
        let uri = format!("/api/students/{}/price", ivan.id);

        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"price": 1500}))).await,
            (StatusCode::OK, json!({"price": 1500}))
        );
        // Цена видна в списке учеников.
        let (_, list) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(list[0]["price"], 1500);
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"price": 0}))).await,
            (StatusCode::OK, json!({"price": 0}))
        );
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"price": null}))).await,
            (StatusCode::OK, json!({"price": null}))
        );
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"price": -1}))).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_PRICE))
        );
        assert_eq!(
            send(&app, Method::PUT, "/api/students/999/price", Some(json!({"price": 100}))).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        for body in [json!({}), json!({"price": "x"}), json!({"price": 1.5})] {
            assert_eq!(
                send(&app, Method::PUT, &uri, Some(body)).await,
                (StatusCode::BAD_REQUEST, err(BAD))
            );
        }
        assert_eq!(
            send(&app, Method::PUT, "/api/students/abc/price", Some(json!({"price": 100}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn payments_create_and_list() {
        let app = testing::app("payments-create").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let uri = format!("/api/students/{}/payments", ivan.id);

        // Пустая история.
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (
                StatusCode::OK,
                json!({"price": null, "payments": [], "series": [],
                    "settings": {"individual": "package", "group": "package",
                        "recipient": "student", "parent_linked": false},
                    "consumptions": [], "pending": []})
            )
        );
        state.db.set_student_price(ivan.id, Some(1500)).await.unwrap();

        // Создание без серии: точная форма ответа.
        let (status, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let first = body["id"].as_i64().unwrap();
        let stored = state.db.payment_by_id(first).await.unwrap().unwrap();
        assert_eq!(
            body,
            json!({"id": first, "student_id": ivan.id, "series_id": null,
                "lesson_id": null,
                "lessons": 4, "amount": 6000, "due": "2026-12-15",
                "paid": false, "paid_at": null,
                "created_at": iso(config.local(stored.created_at)),
                "remaining": 4, "receipt_count": 0})
        );

        // Второй счёт: список по убыванию id, сводка в списке учеников — текущий.
        let (_, second) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lessons": 1, "amount": 1500, "due": "2026-12-15"})),
        )
        .await;
        let second_id = second["id"].as_i64().unwrap();
        assert!(second_id > first);
        let (status, list) = send(&app, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list["price"], 1500);
        assert_eq!(list["payments"].as_array().unwrap().len(), 2);
        assert_eq!(list["payments"][0], second);
        assert_eq!(list["payments"][1], body);
        let (_, students) = send(&app, Method::GET, "/api/students", None).await;
        assert_eq!(
            students[0]["payment"],
            json!({"id": second_id, "lessons": 1, "amount": 1500,
                "due": "2026-12-15", "paid": false})
        );

        // Проверки числа занятий и суммы.
        for lessons in [0, -2] {
            assert_eq!(
                send(&app, Method::POST, &uri,
                    Some(json!({"lessons": lessons, "amount": 100, "due": "2026-12-15"}))).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_LESSONS))
            );
        }
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"lessons": 1, "amount": -1, "due": "2026-12-15"}))).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_AMOUNT))
        );
        // Битое тело: нет поля, неверный формат даты, слишком далёкая дата.
        for b in [
            json!({"amount": 100, "due": "2026-12-15"}),
            json!({"lessons": 1, "amount": 100, "due": "15.12.2026"}),
            json!({"lessons": 1, "amount": 100}),
        ] {
            assert_eq!(
                send(&app, Method::POST, &uri, Some(b)).await,
                (StatusCode::BAD_REQUEST, err(BAD))
            );
        }
        let far = config.now().date_naive() + TimeDelta::days(3661);
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"lessons": 1, "amount": 100, "due": far.to_string()}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        // Несуществующий и неактивный ученик.
        assert_eq!(
            send(&app, Method::POST, "/api/students/999/payments",
                Some(json!({"lessons": 1, "amount": 100, "due": "2026-12-15"}))).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        let maria = student(&state.db, 43, "Мария").await;
        state.db.deactivate_student(maria.user_id).await.unwrap();
        assert_eq!(
            send(&app, Method::POST, &format!("/api/students/{}/payments", maria.id),
                Some(json!({"lessons": 1, "amount": 100, "due": "2026-12-15"}))).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        assert_eq!(
            send(&app, Method::GET, &format!("/api/students/{}/payments", maria.id), None).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        assert_eq!(
            send(&app, Method::GET, "/api/students/999/payments", None).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
    }

    #[tokio::test]
    async fn payments_update_and_delete() {
        let app = testing::app("payments-update").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let p = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due(), now_utc(config))
            .await
            .unwrap();
        let uri = format!("/api/payments/{}", p.id);
        let put = |body: Value| {
            let app = &app;
            let uri = uri.clone();
            async move { send(app, Method::PUT, &uri, Some(body)).await }
        };

        // Оплата ставит paid_at.
        let (status, paid) = put(json!({"paid": true})).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(paid["paid"], true);
        let paid_at = paid["paid_at"].as_str().unwrap().to_string();
        let stored = state.db.payment_by_id(p.id).await.unwrap().unwrap();
        assert_eq!(paid_at, iso(config.local(stored.paid_at.unwrap())));
        // Повторная оплата и правка полей не трогают paid_at.
        let (_, again) = put(json!({"paid": true})).await;
        assert_eq!(again["paid_at"], paid_at);
        let (_, edited) = put(json!({"amount": 5000, "lessons": 5, "due": "2027-01-20"})).await;
        assert_eq!(edited["amount"], 5000);
        assert_eq!(edited["lessons"], 5);
        assert_eq!(edited["due"], "2027-01-20");
        assert_eq!(edited["paid"], true);
        assert_eq!(edited["paid_at"], paid_at);
        // Снятие оплаты очищает paid_at.
        let (_, unpaid) = put(json!({"paid": false})).await;
        assert_eq!(unpaid["paid"], false);
        assert_eq!(unpaid["paid_at"], Value::Null);
        // Пустой патч ничего не меняет.
        let (_, same) = put(json!({})).await;
        assert_eq!(same, unpaid);
        // Проверки полей и битое тело.
        assert_eq!(
            put(json!({"lessons": 0})).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_LESSONS))
        );
        assert_eq!(
            put(json!({"amount": -1})).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_AMOUNT))
        );
        assert_eq!(
            put(json!({"due": "20.01.2027"})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            put(json!({"paid": "yes"})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        // Несуществующий счёт.
        assert_eq!(
            send(&app, Method::PUT, "/api/payments/999", Some(json!({"paid": true}))).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        // Удаление: 204, затем 404 и на удаление, и на правку.
        assert_eq!(
            send(&app, Method::DELETE, &uri, None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            send(&app, Method::DELETE, &uri, None).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"paid": true}))).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
    }

    #[tokio::test]
    async fn series_options_and_ownership() {
        let app = testing::app("payments-series").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let python = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(python.id, ivan.id).await.unwrap();
        let others = state.db.upsert_group("Другие").await.unwrap();
        state.db.toggle_member(others.id, maria.id).await.unwrap();
        let own = two_lessons(&app, Who::Student(ivan.id), 10).await;
        let group = two_lessons(&app, Who::Group(python.id), 12).await;
        let foreign = two_lessons(&app, Who::Group(others.id), 14).await;
        let uri = format!("/api/students/{}/payments", ivan.id);

        // В форме — своя серия и серия своей группы; чужой нет. Порядок по первому уроку.
        let (status, body) = send(&app, Method::GET, &uri, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body["series"],
            json!([
                {"series_id": own[0], "title": "Иван", "lessons": 2,
                    "first": tomorrow(config, 10).date().to_string()},
                {"series_id": group[0], "title": "👥 Python", "lessons": 2,
                    "first": tomorrow(config, 12).date().to_string()},
            ])
        );
        // Счёт по групповой серии создаётся.
        let (status, created) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"series_id": group[0], "lessons": 2, "amount": 3000, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(created["series_id"], group[0]);
        // Чужая и несуществующая серия — отказ.
        for sid in [foreign[0], 99999] {
            assert_eq!(
                send(&app, Method::POST, &uri,
                    Some(json!({"series_id": sid, "lessons": 1, "amount": 100, "due": "2026-12-15"}))).await,
                (StatusCode::NOT_FOUND, err(SERIES_GONE))
            );
        }
        // Частичная отмена: серия остаётся, активных уроков меньше.
        state.db.cancel_lesson(group[1]).await.unwrap();
        let (_, body) = send(&app, Method::GET, &uri, None).await;
        assert_eq!(body["series"][1]["lessons"], 1);
        // Полная отмена своей серии убирает её из формы и запрещает создание.
        for id in &own {
            state.db.cancel_lesson(*id).await.unwrap();
        }
        let (_, body) = send(&app, Method::GET, &uri, None).await;
        assert_eq!(body["series"].as_array().unwrap().len(), 1);
        assert_eq!(body["series"][0]["series_id"], group[0]);
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"series_id": own[0], "lessons": 1, "amount": 100, "due": "2026-12-15"}))).await,
            (StatusCode::NOT_FOUND, err(SERIES_GONE))
        );
    }

    #[tokio::test]
    async fn stats_month() {
        let app = testing::app("payments-stats").await;
        let state = &app.state;
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let create = |student_id: i64, lessons: i64, amount: i64| {
            let app = &app;
            async move {
                let (_, body) = send(
                    app,
                    Method::POST,
                    &format!("/api/students/{student_id}/payments"),
                    Some(json!({"lessons": lessons, "amount": amount, "due": "2026-12-15"})),
                )
                .await;
                body["id"].as_i64().unwrap()
            }
        };
        let p1 = create(ivan.id, 2, 3000).await;
        create(ivan.id, 1, 1500).await;
        create(maria.id, 1, 500).await;
        // Оплата сейчас попадает в текущий месяц пояса репетитора (в тестах UTC).
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{p1}"), Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        let now = app.state.config.now();
        let month = format!("{:04}-{:02}", now.year(), now.month());
        assert_eq!(
            send(&app, Method::GET, &format!("/api/payments/stats?month={month}"), None).await,
            (StatusCode::OK, json!({"month": month, "paid_count": 1, "paid_amount": 3000,
                "unpaid_count": 2, "unpaid_amount": 2000}))
        );
        // Мягкое удаление ученика не списывает долг.
        assert_eq!(
            send(&app, Method::DELETE, &format!("/api/students/{}", maria.id), None).await.0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            send(&app, Method::GET, &format!("/api/payments/stats?month={month}"), None).await,
            (StatusCode::OK, json!({"month": month, "paid_count": 1, "paid_amount": 3000,
                "unpaid_count": 2, "unpaid_amount": 2000}))
        );
        // Пустой месяц и нормализация однозначного месяца.
        assert_eq!(
            send(&app, Method::GET, "/api/payments/stats?month=2020-1", None).await,
            (StatusCode::OK, json!({"month": "2020-01", "paid_count": 0, "paid_amount": 0,
                "unpaid_count": 2, "unpaid_amount": 2000}))
        );
        // Отсутствующий и неверный месяц — 400.
        for query in ["", "?month=", "?month=2026-13", "?month=2026-00", "?month=abc", "?month=2026-11-01"] {
            assert_eq!(
                send(&app, Method::GET, &format!("/api/payments/stats{query}"), None).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{query}"
            );
        }
    }

    #[tokio::test]
    async fn payments_auth_and_bad_body() {
        let app = testing::app("payments-auth").await;
        let state = &app.state;
        testing::student(&state.db, 42, "Иван").await;
        let routes: [(Method, &str, Option<Value>); 9] = [
            (Method::PUT, "/api/students/1/price", Some(json!({"price": 100}))),
            (
                Method::PUT,
                "/api/students/1/payment-settings",
                Some(json!({"individual": "package"})),
            ),
            (Method::GET, "/api/students/1/payments", None),
            (
                Method::POST,
                "/api/students/1/payments",
                Some(json!({"lessons": 1, "amount": 100, "due": "2026-12-15"})),
            ),
            (Method::PUT, "/api/payments/1", Some(json!({"paid": true}))),
            (Method::DELETE, "/api/payments/1", None),
            (Method::GET, "/api/payments/stats?month=2026-11", None),
            (
                Method::POST,
                "/api/students/1/consumptions",
                Some(json!({"payment_id": 1, "delta": -1})),
            ),
            (
                Method::POST,
                "/api/consumptions/1/resolve",
                Some(json!({"decision": "consume"})),
            ),
        ];
        for (method, uri, body) in routes {
            assert_eq!(
                testing::call(&app.router, method.clone(), uri, None, body.clone()).await,
                (StatusCode::UNAUTHORIZED, err(NO_AUTH)),
                "{method} {uri}"
            );
            assert_eq!(
                testing::call(&app.router, method.clone(), uri, Some(42), body.clone()).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                "{method} {uri}"
            );
            if body.is_some() {
                assert_eq!(
                    send(&app, method.clone(), uri, None).await,
                    (StatusCode::BAD_REQUEST, err(BAD)),
                    "{method} {uri}"
                );
            }
        }
        // Роли на трёх пишущих маршрутах: ученик, родитель и посторонний — 403.
        // Экстрактор `Tutor` отказывает раньше тела и сервиса, id могут не существовать.
        let _olga = testing::parent(&state.db, 55, "Ольга").await;
        let writes = [
            (
                Method::POST,
                "/api/students/1/payments",
                json!({"lesson_id": 1, "lessons": 1, "amount": 100, "due": "2026-12-15"}),
            ),
            (
                Method::POST,
                "/api/students/1/consumptions",
                json!({"payment_id": 1, "delta": -1}),
            ),
            (
                Method::POST,
                "/api/consumptions/1/resolve",
                json!({"decision": "consume"}),
            ),
        ];
        for (method, uri, body) in writes {
            for user in [Some(42), Some(55), Some(777)] {
                assert_eq!(
                    testing::call(&app.router, method.clone(), uri, user, Some(body.clone())).await,
                    (StatusCode::FORBIDDEN, err(TUTOR_ONLY)),
                    "{method} {uri}"
                );
            }
        }
        // Битый id в пути. GET /api/payments/{id} не существует (405), поэтому PUT/DELETE.
        assert_eq!(
            send(&app, Method::GET, "/api/students/abc/payments", None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::PUT, "/api/payments/abc", Some(json!({"paid": true}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::DELETE, "/api/payments/abc", None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/students/abc/consumptions",
                Some(json!({"payment_id": 1, "delta": -1}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/consumptions/abc/resolve",
                Some(json!({"decision": "consume"}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[test]
    fn month_parse() {
        assert_eq!(parse_month("2026-11"), Some((2026, 11)));
        assert_eq!(parse_month("2026-1"), Some((2026, 1)));
        for bad in [
            "", "2026", "2026-13", "2026-00", "26-11", "2026-111",
            "2026-11-01", "abcd-ef", "2026-+1", "2026--1",
        ] {
            assert_eq!(parse_month(bad), None, "{bad}");
        }
    }

    #[tokio::test]
    async fn settings_patch_and_roles() {
        let app = testing::app("payments-settings").await;
        let state = &app.state;
        let ivan = student(&state.db, 42, "Иван").await;
        let uri = format!("/api/students/{}/payment-settings", ivan.id);
        let defaults = json!({"individual": "package", "group": "package",
            "recipient": "student", "parent_linked": false});

        // Пустой патч — не ошибка и ничего не меняет.
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({}))).await,
            (StatusCode::OK, defaults.clone())
        );
        // Частичная правка: остальные поля не меняются.
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"recipient": "both"}))).await,
            (
                StatusCode::OK,
                json!({"individual": "package", "group": "package",
                    "recipient": "both", "parent_linked": false})
            )
        );
        assert_eq!(
            state.db.student_by_id(ivan.id).await.unwrap().unwrap().payment_reminder_recipient,
            ReminderRecipient::Both
        );
        // Полная правка.
        assert_eq!(
            send(
                &app,
                Method::PUT,
                &uri,
                Some(json!({"individual": "per_lesson", "group": "per_lesson",
                    "recipient": "parent"}))
            )
            .await,
            (
                StatusCode::OK,
                json!({"individual": "per_lesson", "group": "per_lesson",
                    "recipient": "parent", "parent_linked": false})
            )
        );
        // Ещё одна частичная: меняется только названное поле.
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"individual": "package"}))).await,
            (
                StatusCode::OK,
                json!({"individual": "package", "group": "per_lesson",
                    "recipient": "parent", "parent_linked": false})
            )
        );
        // Явный null — то же, что отсутствие поля.
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"group": null}))).await,
            (
                StatusCode::OK,
                json!({"individual": "package", "group": "per_lesson",
                    "recipient": "parent", "parent_linked": false})
            )
        );
        // Неверные строки enum, тип и не-объект — 400 на границе.
        for body in [
            json!({"individual": "weekly"}),
            json!({"group": "PerLesson"}),
            json!({"recipient": "tutor"}),
            json!({"individual": 5}),
            json!("x"),
        ] {
            assert_eq!(
                send(&app, Method::PUT, &uri, Some(body.clone())).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{body}"
            );
        }
        assert_eq!(
            testing::call(&app.router, Method::PUT, &uri, Some(TUTOR_ID), None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        // Ученика нет и битый id.
        assert_eq!(
            send(&app, Method::PUT, "/api/students/999/payment-settings",
                Some(json!({"individual": "package"}))).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
        assert_eq!(
            send(&app, Method::PUT, "/api/students/abc/payment-settings",
                Some(json!({"individual": "package"}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        // Роли: только репетитор (ученик ещё активен — деактивация ниже).
        let olga = testing::parent(&state.db, 55, "Ольга").await;
        for user in [Some(42), Some(55), Some(777)] {
            assert_eq!(
                testing::call(
                    &app.router,
                    Method::PUT,
                    &uri,
                    user,
                    Some(json!({"individual": "package"}))
                )
                .await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
        }
        assert_eq!(
            testing::call(&app.router, Method::PUT, &uri, None,
                Some(json!({"individual": "package"}))).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        // Привязанный родитель виден, отвязка — нет.
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({}))).await,
            (
                StatusCode::OK,
                json!({"individual": "package", "group": "per_lesson",
                    "recipient": "parent", "parent_linked": true})
            )
        );
        state.db.unlink_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({}))).await,
            (
                StatusCode::OK,
                json!({"individual": "package", "group": "per_lesson",
                    "recipient": "parent", "parent_linked": false})
            )
        );
        // Неактивному ученику настройки правятся (как цена), список — нет.
        state.db.deactivate_student(ivan.user_id).await.unwrap();
        assert_eq!(
            send(&app, Method::PUT, &uri, Some(json!({"recipient": "student"}))).await,
            (
                StatusCode::OK,
                json!({"individual": "package", "group": "per_lesson",
                    "recipient": "student", "parent_linked": false})
            )
        );
        assert_eq!(
            send(&app, Method::GET, &format!("/api/students/{}/payments", ivan.id), None).await,
            (StatusCode::NOT_FOUND, err("Ученика нет в списке"))
        );
    }

    #[tokio::test]
    async fn payments_extended_read_shape() {
        let app = testing::app("payments-extended").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let uri = format!("/api/students/{}/payments", ivan.id);
        let defaults = json!({"individual": "package", "group": "package",
            "recipient": "student", "parent_linked": false});
        let l1 = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let l2 = book(state, Who::Student(ivan.id), tomorrow(config, 11)).await;
        let python = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(python.id, ivan.id).await.unwrap();
        let g1 = book(state, Who::Group(python.id), tomorrow(config, 12)).await;
        // Фиксированная база в прошлом: строка `paid`, созданная сейчас, всегда новее.
        let t0 = now_utc(config) - TimeDelta::days(10);

        // Пустая история: настройки по умолчанию, журнала и очереди нет.
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (
                StatusCode::OK,
                json!({"price": null, "payments": [], "series": [],
                    "settings": defaults.clone(), "consumptions": [], "pending": []})
            )
        );

        // Пакетный счёт: оплата не создаёт строк журнала (урока у счёта нет).
        let (_, created) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        let p1 = created["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{p1}"),
                Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        let p1r = state.db.payment_by_id(p1).await.unwrap().unwrap();

        // per_lesson счёт через сервис: сервисный путь; маршрутный — в put_paid_per_lesson_consumes.
        let p2 = crate::service::payments::create(
            config, &state.db, ivan.id, None, Some(l1), 1, 1500, due(),
        )
        .await
        .unwrap()
        .unwrap();
        let (status, p2dto) = send(
            &app,
            Method::PUT,
            &format!("/api/payments/{}", p2.id),
            Some(json!({"paid": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let p2r = state.db.payment_by_id(p2.id).await.unwrap().unwrap();
        assert_eq!(
            p2dto,
            json!({"id": p2.id, "student_id": ivan.id, "series_id": null,
                "lesson_id": l1, "lessons": 1, "amount": 1500, "due": "2026-12-15",
                "paid": true, "paid_at": iso(config.local(p2r.paid_at.unwrap())),
                "created_at": iso(config.local(p2r.created_at)),
                "remaining": 0, "receipt_count": 0})
        );

        // Журнал: −1 посещение, +1 ручная правка, 0 очередь; чек на пакетный счёт.
        assert!(
            state.db.insert_consumption(p1, Some(l2), ivan.id, -1,
                ConsumptionReason::Attended, t0).await.unwrap()
        );
        let rm = state.db.add_manual_consumption(p1, ivan.id, 1, t0 + TimeDelta::hours(1))
            .await
            .unwrap();
        assert!(
            state.db.insert_consumption(p1, Some(g1), ivan.id, 0,
                ConsumptionReason::Pending, t0 + TimeDelta::hours(2)).await.unwrap()
        );
        let ra = state.db.consumption_for_lesson(l2, ivan.id).await.unwrap().unwrap();
        let rp = state.db.consumption_for_lesson(g1, ivan.id).await.unwrap().unwrap();
        let pr = state.db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        state.db.add_receipt(p1, "rand", "check.png", "image/png", 10,
            ReceiptRole::Student, ivan.user_id, t0).await.unwrap();

        let p1dto = json!({"id": p1, "student_id": ivan.id, "series_id": null,
            "lesson_id": null, "lessons": 4, "amount": 6000, "due": "2026-12-15",
            "paid": true, "paid_at": iso(config.local(p1r.paid_at.unwrap())),
            "created_at": iso(config.local(p1r.created_at)),
            "remaining": 4, "receipt_count": 1});
        // 4 − 1 посещение + 1 ручная правка + 0 очередь = 4.
        let consumption = |id: i64, payment_id: i64, lesson_id: Option<i64>, delta: i64,
                           reason: &str, created_at: chrono::DateTime<chrono::Utc>,
                           lesson_start: Option<chrono::DateTime<chrono::Utc>>| {
            json!({"id": id, "payment_id": payment_id, "lesson_id": lesson_id,
                "student_id": ivan.id, "delta": delta, "reason": reason,
                "created_at": iso(config.local(created_at)),
                "lesson_start": lesson_start.map(|at| iso(config.local(at)))})
        };
        assert_eq!(
            send(&app, Method::GET, &uri, None).await,
            (
                StatusCode::OK,
                json!({
                    "price": null,
                    "payments": [p2dto, p1dto],
                    "series": [],
                    "settings": defaults.clone(),
                    "consumptions": [
                        consumption(pr.id, p2.id, Some(l1), -1, "paid", pr.created_at,
                            Some(tomorrow(config, 10).and_utc())),
                        consumption(rp.id, p1, Some(g1), 0, "pending", rp.created_at,
                            Some(tomorrow(config, 12).and_utc())),
                        consumption(rm.id, p1, None, 1, "manual", rm.created_at, None),
                        consumption(ra.id, p1, Some(l2), -1, "attended", ra.created_at,
                            Some(tomorrow(config, 11).and_utc())),
                    ],
                    "pending": [
                        {"id": rp.id, "student_id": ivan.id, "student_name": "Иван",
                            "lesson_id": g1,
                            "lesson_start": iso(config.local(tomorrow(config, 12).and_utc())),
                            "lesson_title": "👥 Python",
                            "created_at": iso(config.local(rp.created_at))},
                    ],
                })
            )
        );

        // Настройки, сохранённые маршрутом, видны и в чтении списка.
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/students/{}/payment-settings", ivan.id),
                Some(json!({"individual": "per_lesson"}))).await.0,
            StatusCode::OK
        );
        let (_, body) = send(&app, Method::GET, &uri, None).await;
        assert_eq!(body["settings"]["individual"], "per_lesson");

        // Остаток по базе: 4 − 1 + 1 + 0 и 1 − 1.
        assert_eq!(state.db.payment_balance(p1).await.unwrap(), Some(4));
        assert_eq!(state.db.payment_balance(p2.id).await.unwrap(), Some(0));
    }

    #[tokio::test]
    async fn payments_create_per_lesson() {
        let app = testing::app("payments-per-lesson").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let l1 = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let l2 = book(state, Who::Student(ivan.id), tomorrow(config, 11)).await;
        let ml = book(state, Who::Student(maria.id), tomorrow(config, 13)).await;
        let python = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(python.id, ivan.id).await.unwrap();
        state.db.toggle_member(python.id, maria.id).await.unwrap();
        let gl = book(state, Who::Group(python.id), tomorrow(config, 12)).await;
        let others = state.db.upsert_group("Другие").await.unwrap();
        state.db.toggle_member(others.id, maria.id).await.unwrap();
        let fl = book(state, Who::Group(others.id), tomorrow(config, 14)).await;
        let uri = format!("/api/students/{}/payments", ivan.id);
        let muri = format!("/api/students/{}/payments", maria.id);

        // Счёт за свой урок: точная форма ответа и привязка к уроку.
        let (status, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lesson_id": l1, "lessons": 1, "amount": 1500, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let stored = state.db.payment_by_id(body["id"].as_i64().unwrap()).await.unwrap().unwrap();
        assert_eq!(
            body,
            json!({"id": stored.id, "student_id": ivan.id, "series_id": null,
                "lesson_id": l1, "lessons": 1, "amount": 1500, "due": "2026-12-15",
                "paid": false, "paid_at": null,
                "created_at": iso(config.local(stored.created_at)),
                "remaining": 1, "receipt_count": 0})
        );
        assert_eq!(state.db.payment_for_lesson(ivan.id, l1).await.unwrap(), Some(stored));
        // Выставление счёта ничего не списывает.
        assert_eq!(state.db.consumption_for_lesson(l1, ivan.id).await.unwrap(), None);

        // Групповой урок: каждому участнику свой счёт, автоматом не создаётся.
        let (status, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lesson_id": gl, "lessons": 1, "amount": 1500, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_id"], gl);
        assert_eq!(state.db.payment_for_lesson(maria.id, gl).await.unwrap(), None);
        let (status, body) = send(
            &app,
            Method::POST,
            &muri,
            Some(json!({"lesson_id": gl, "lessons": 1, "amount": 1500, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_id"], gl);

        // За урок — ровно одно занятие.
        for lessons in [0, -1, 2, 4] {
            assert_eq!(
                send(&app, Method::POST, &uri,
                    Some(json!({"lesson_id": l2, "lessons": lessons, "amount": 1500,
                        "due": "2026-12-15"}))).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_LESSONS)),
                "{lessons}"
            );
        }
        // Урока нет, урок отменён, урок чужой (личный и групповой).
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"lesson_id": 99999, "lessons": 1, "amount": 1500,
                    "due": "2026-12-15"}))).await,
            (StatusCode::NOT_FOUND, err(LESSON_GONE))
        );
        state.db.cancel_lesson(l2).await.unwrap();
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"lesson_id": l2, "lessons": 1, "amount": 1500,
                    "due": "2026-12-15"}))).await,
            (StatusCode::CONFLICT, err(LESSON_CANCELLED))
        );
        for lesson in [ml, fl] {
            assert_eq!(
                send(&app, Method::POST, &uri,
                    Some(json!({"lesson_id": lesson, "lessons": 1, "amount": 1500,
                        "due": "2026-12-15"}))).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(LESSON_FOREIGN)),
                "{lesson}"
            );
        }
        // Проверка суммы остаётся.
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"lesson_id": l1, "lessons": 1, "amount": -1,
                    "due": "2026-12-15"}))).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_AMOUNT))
        );
        // Тип поля и явный null: null — тот же пакетный счёт, что и отсутствие поля.
        assert_eq!(
            send(&app, Method::POST, &uri,
                Some(json!({"lesson_id": "x", "lessons": 1, "amount": 100,
                    "due": "2026-12-15"}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        let (status, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lesson_id": null, "lessons": 2, "amount": 3000, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lesson_id"], Value::Null);
        assert_eq!(body["remaining"], 2);
        // Отказы ничего не записали: у Ивана свои три счёта, у Марии — один.
        assert_eq!(state.db.payments_for_student(ivan.id).await.unwrap().len(), 3);
        assert_eq!(state.db.payments_for_student(maria.id).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn manual_adjust_route() {
        let app = testing::app("payments-manual").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let ivan_uri = format!("/api/students/{}/payments", ivan.id);
        let maria_uri = format!("/api/students/{}/payments", maria.id);
        let (_, body) = send(
            &app,
            Method::POST,
            &ivan_uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        let p = body["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{p}"),
                Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        let muri = format!("/api/students/{}/consumptions", ivan.id);

        // −1: точная форма строки журнала, урок у ручной правки пуст.
        let (status, body) = send(
            &app,
            Method::POST,
            &muri,
            Some(json!({"payment_id": p, "delta": -1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let stored = state.db.consumption_by_id(body["id"].as_i64().unwrap()).await.unwrap().unwrap();
        assert_eq!(
            body,
            json!({"id": stored.id, "payment_id": p, "lesson_id": null,
                "student_id": ivan.id, "delta": -1, "reason": "manual",
                "created_at": iso(config.local(stored.created_at)),
                "lesson_start": null})
        );
        assert_eq!(state.db.payment_balance(p).await.unwrap(), Some(3));

        // +1: возврат занятия в остаток.
        let (status, body) = send(
            &app,
            Method::POST,
            &muri,
            Some(json!({"payment_id": p, "delta": 1})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["delta"], 1);
        assert_eq!(state.db.payment_balance(p).await.unwrap(), Some(4));
        // Ручные строки без урока сосуществуют (UNIQUE только по паре урока и ученика).
        assert_eq!(state.db.consumptions_for_student(ivan.id).await.unwrap().len(), 2);

        // Правка не ±1 — отказ сервиса (не serde): целые 0/2/−2 доходят до проверки.
        for delta in [0, 2, -2] {
            assert_eq!(
                send(&app, Method::POST, &muri,
                    Some(json!({"payment_id": p, "delta": delta}))).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(BAD_DELTA)),
                "{delta}"
            );
        }
        // Счёта нет и счёт чужой (чужой выглядит как отсутствующий).
        assert_eq!(
            send(&app, Method::POST, &muri,
                Some(json!({"payment_id": 999, "delta": -1}))).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        let (_, body) = send(
            &app,
            Method::POST,
            &maria_uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        let mp = body["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{mp}"),
                Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        assert_eq!(
            send(&app, Method::POST, &muri,
                Some(json!({"payment_id": mp, "delta": -1}))).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(state.db.payment_balance(mp).await.unwrap(), Some(4));

        // Неоплаченный счёт: и −1, и +1 — 409.
        let (_, body) = send(
            &app,
            Method::POST,
            &ivan_uri,
            Some(json!({"lessons": 2, "amount": 3000, "due": "2026-12-15"})),
        )
        .await;
        let pu = body["id"].as_i64().unwrap();
        for delta in [-1, 1] {
            assert_eq!(
                send(&app, Method::POST, &muri,
                    Some(json!({"payment_id": pu, "delta": delta}))).await,
                (StatusCode::CONFLICT, err(PAYMENT_UNPAID)),
                "{delta}"
            );
        }
        // Неизвестный ученик в пути: отдельной проверки нет, решает принадлежность счёта.
        assert_eq!(
            send(&app, Method::POST, "/api/students/999/consumptions",
                Some(json!({"payment_id": p, "delta": -1}))).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );

        // Границы остатка: 4 × −1 до нуля, дальше отказ; +1 возвращает занятие.
        for _ in 0..4 {
            assert_eq!(
                send(&app, Method::POST, &muri,
                    Some(json!({"payment_id": p, "delta": -1}))).await.0,
                StatusCode::OK
            );
        }
        assert_eq!(state.db.payment_balance(p).await.unwrap(), Some(0));
        assert_eq!(
            send(&app, Method::POST, &muri,
                Some(json!({"payment_id": p, "delta": -1}))).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BALANCE_EMPTY))
        );
        assert_eq!(
            send(&app, Method::POST, &muri,
                Some(json!({"payment_id": p, "delta": 1}))).await.0,
            StatusCode::OK
        );
        assert_eq!(state.db.payment_balance(p).await.unwrap(), Some(1));
        // И до полного: 3 × +1, дальше отказ.
        for _ in 0..3 {
            assert_eq!(
                send(&app, Method::POST, &muri,
                    Some(json!({"payment_id": p, "delta": 1}))).await.0,
                StatusCode::OK
            );
        }
        assert_eq!(state.db.payment_balance(p).await.unwrap(), Some(4));
        assert_eq!(
            send(&app, Method::POST, &muri,
                Some(json!({"payment_id": p, "delta": 1}))).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(BALANCE_FULL))
        );

        // Отказы ничего не записали: 2 начальные + 4 до нуля + 1 возврат + 3 до полного.
        assert_eq!(state.db.consumptions_for_student(ivan.id).await.unwrap().len(), 10);

        // Битые тела, отсутствие тела и битый id в пути.
        for body in [
            json!({}),
            json!({"payment_id": p}),
            json!({"delta": -1}),
            json!({"payment_id": "x", "delta": -1}),
            json!({"payment_id": p, "delta": "x"}),
            json!({"payment_id": p, "delta": 1.5}),
            json!("x"),
        ] {
            assert_eq!(
                send(&app, Method::POST, &muri, Some(body.clone())).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{body}"
            );
        }
        assert_eq!(
            testing::call(&app.router, Method::POST, &muri, Some(TUTOR_ID), None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/students/abc/consumptions",
                Some(json!({"payment_id": p, "delta": -1}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn resolve_route() {
        let app = testing::app("payments-resolve").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let uri = format!("/api/students/{}/payments", ivan.id);
        let l1 = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let l2 = book(state, Who::Student(ivan.id), tomorrow(config, 11)).await;
        let l3 = book(state, Who::Student(ivan.id), tomorrow(config, 13)).await;
        let l4 = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        let (_, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        let p1 = body["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{p1}"),
                Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        let t0 = now_utc(config) - TimeDelta::days(10);
        let ruri = |id: i64| format!("/api/consumptions/{id}/resolve");

        // «Списать»: обновляется та же строка, время очереди сохраняется.
        assert!(
            state.db.insert_consumption(p1, Some(l1), ivan.id, 0,
                ConsumptionReason::Pending, t0).await.unwrap()
        );
        let r1 = state.db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert_eq!(
            send(&app, Method::POST, &ruri(r1.id),
                Some(json!({"decision": "consume"}))).await,
            (StatusCode::OK, json!({"id": r1.id, "payment_id": p1, "lesson_id": l1,
                "student_id": ivan.id, "delta": -1, "reason": "absence_burn",
                "created_at": iso(config.local(t0)),
                "lesson_start": iso(config.local(tomorrow(config, 10).and_utc()))}))
        );
        assert_eq!(state.db.payment_balance(p1).await.unwrap(), Some(3));
        let (_, list) = send(&app, Method::GET, &uri, None).await;
        assert_eq!(list["pending"], json!([]));

        // «Простить»: delta 0, счёт и время очереди не меняются.
        assert!(
            state.db.insert_consumption(p1, Some(l2), ivan.id, 0,
                ConsumptionReason::Pending, t0 + TimeDelta::hours(1)).await.unwrap()
        );
        let r2 = state.db.consumption_for_lesson(l2, ivan.id).await.unwrap().unwrap();
        assert_eq!(
            send(&app, Method::POST, &ruri(r2.id),
                Some(json!({"decision": "forgive"}))).await,
            (StatusCode::OK, json!({"id": r2.id, "payment_id": p1, "lesson_id": l2,
                "student_id": ivan.id, "delta": 0, "reason": "forgiven",
                "created_at": iso(config.local(t0 + TimeDelta::hours(1))),
                "lesson_start": iso(config.local(tomorrow(config, 11).and_utc()))}))
        );
        assert_eq!(state.db.payment_balance(p1).await.unwrap(), Some(3));

        // Повторное решение и не-pending строки: 409, строка не меняется.
        for id in [r1.id, r2.id] {
            for decision in ["consume", "forgive"] {
                assert_eq!(
                    send(&app, Method::POST, &ruri(id),
                        Some(json!({"decision": decision}))).await,
                    (StatusCode::CONFLICT, err(NOT_PENDING)),
                    "{id} {decision}"
                );
            }
        }
        assert!(
            state.db.insert_consumption(p1, Some(l3), ivan.id, -1,
                ConsumptionReason::Attended, t0 + TimeDelta::hours(2)).await.unwrap()
        );
        let ra = state.db.consumption_for_lesson(l3, ivan.id).await.unwrap().unwrap();
        let rm = state.db.add_manual_consumption(p1, ivan.id, 1, t0 + TimeDelta::hours(3))
            .await
            .unwrap();
        for id in [ra.id, rm.id] {
            let before = state.db.consumption_by_id(id).await.unwrap().unwrap();
            for decision in ["consume", "forgive"] {
                assert_eq!(
                    send(&app, Method::POST, &ruri(id),
                        Some(json!({"decision": decision}))).await,
                    (StatusCode::CONFLICT, err(NOT_PENDING)),
                    "{id} {decision}"
                );
            }
            assert_eq!(state.db.consumption_by_id(id).await.unwrap(), Some(before), "{id}");
        }

        // Строки нет — 404 на любое решение.
        for decision in ["consume", "forgive"] {
            assert_eq!(
                send(&app, Method::POST, "/api/consumptions/999/resolve",
                    Some(json!({"decision": decision}))).await,
                (StatusCode::NOT_FOUND, err(CONSUMPTION_GONE))
            );
        }

        // Остатка нет: списание отказывает, строка остаётся в очереди.
        assert!(
            state.db.insert_consumption(p1, Some(l4), ivan.id, 0,
                ConsumptionReason::Pending, t0 + TimeDelta::hours(4)).await.unwrap()
        );
        let r3 = state.db.consumption_for_lesson(l4, ivan.id).await.unwrap().unwrap();
        // 4 − 1 (списание) − 1 (посещение) + 1 (ручная правка) = 3.
        assert_eq!(state.db.payment_balance(p1).await.unwrap(), Some(3));
        for _ in 0..3 {
            state.db.add_manual_consumption(p1, ivan.id, -1, t0).await.unwrap();
        }
        assert_eq!(state.db.payment_balance(p1).await.unwrap(), Some(0));
        assert_eq!(state.db.fifo_payment(ivan.id).await.unwrap(), None);
        assert_eq!(
            send(&app, Method::POST, &ruri(r3.id),
                Some(json!({"decision": "consume"}))).await,
            (StatusCode::CONFLICT, err(NO_BALANCE))
        );
        let pending = state.db.consumption_by_id(r3.id).await.unwrap().unwrap();
        assert_eq!(pending.reason, ConsumptionReason::Pending);
        assert_eq!(pending.delta, 0);
        assert_eq!(pending.payment_id, p1);
        assert_eq!(pending.created_at, t0 + TimeDelta::hours(4));
        // Новый оплаченный счёт: FIFO выбирается заново на момент решения.
        let (_, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        let p2 = body["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{p2}"),
                Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        let (status, body) = send(&app, Method::POST, &ruri(r3.id),
            Some(json!({"decision": "consume"}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], r3.id);
        assert_eq!(body["payment_id"], p2);
        assert_eq!(body["reason"], "absence_burn");
        assert_eq!(body["delta"], -1);
        assert_eq!(body["created_at"], iso(config.local(t0 + TimeDelta::hours(4))));
        assert_eq!(state.db.payment_balance(p1).await.unwrap(), Some(0));
        assert_eq!(state.db.payment_balance(p2).await.unwrap(), Some(3));

        // Неизвестное решение и битые тела/пути — 400 на границе.
        for body in [
            json!({"decision": "burn"}),
            json!({"decision": "Consume"}),
            json!({"decision": 5}),
            json!({"decision": null}),
            json!({}),
            json!("x"),
        ] {
            assert_eq!(
                send(&app, Method::POST, &ruri(r1.id), Some(body.clone())).await,
                (StatusCode::BAD_REQUEST, err(BAD)),
                "{body}"
            );
        }
        assert_eq!(
            testing::call(&app.router, Method::POST, &ruri(r1.id), Some(TUTOR_ID), None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            send(&app, Method::POST, "/api/consumptions/abc/resolve",
                Some(json!({"decision": "consume"}))).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn put_paid_per_lesson_consumes() {
        let app = testing::app("payments-put-per-lesson").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let uri = format!("/api/students/{}/payments", ivan.id);
        let l1 = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;

        // Весь путь только через маршруты: счёт за урок, затем отметка оплаты.
        let (status, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lesson_id": l1, "lessons": 1, "amount": 1500, "due": "2026-12-15"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let p = body["id"].as_i64().unwrap();
        assert_eq!(body["remaining"], 1);
        assert_eq!(body["paid"], false);

        let (status, body) = send(
            &app,
            Method::PUT,
            &format!("/api/payments/{p}"),
            Some(json!({"paid": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let stored = state.db.payment_by_id(p).await.unwrap().unwrap();
        assert_eq!(
            body,
            json!({"id": p, "student_id": ivan.id, "series_id": null,
                "lesson_id": l1, "lessons": 1, "amount": 1500, "due": "2026-12-15",
                "paid": true, "paid_at": iso(config.local(stored.paid_at.unwrap())),
                "created_at": iso(config.local(stored.created_at)),
                "remaining": 0, "receipt_count": 0})
        );

        // Ровно одна строка `paid`/−1 с уроком счёта.
        let c = state.db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert_eq!(c.payment_id, p);
        assert_eq!(c.student_id, ivan.id);
        assert_eq!(c.delta, -1);
        assert_eq!(c.reason, ConsumptionReason::Paid);
        assert_eq!(c.lesson_id, Some(l1));
        assert_eq!(state.db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);

        // Повторная оплата: без второй строки и без нового paid_at.
        let (_, again) = send(
            &app,
            Method::PUT,
            &format!("/api/payments/{p}"),
            Some(json!({"paid": true})),
        )
        .await;
        assert_eq!(again["paid_at"], body["paid_at"]);
        assert_eq!(state.db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);
        let same = state.db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert_eq!(same.created_at, c.created_at);

        // Снятие оплаты строку журнала не отменяет.
        let (status, body) = send(
            &app,
            Method::PUT,
            &format!("/api/payments/{p}"),
            Some(json!({"paid": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["paid"], false);
        assert_eq!(body["paid_at"], Value::Null);
        assert_eq!(body["remaining"], 0);
        assert_eq!(state.db.consumption_for_lesson(l1, ivan.id).await.unwrap(), Some(c));

        // Пакетный счёт при оплате строк не пишет.
        let (_, body) = send(
            &app,
            Method::POST,
            &uri,
            Some(json!({"lessons": 4, "amount": 6000, "due": "2026-12-15"})),
        )
        .await;
        let package = body["id"].as_i64().unwrap();
        assert_eq!(
            send(&app, Method::PUT, &format!("/api/payments/{package}"),
                Some(json!({"paid": true}))).await.0,
            StatusCode::OK
        );
        assert_eq!(state.db.consumptions_for_student(ivan.id).await.unwrap().len(), 1);
    }
}