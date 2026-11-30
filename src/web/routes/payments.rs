//! Репетитор: цена ученика, счета за пакеты занятий и статистика оплат.
use crate::{
    db::PaymentPatch,
    service::{self, Refusal, payments},
    web::{
        AppState,
        auth::Tutor,
        dto::{PaymentDto, SeriesDto},
        error::ApiError,
        extract::{ApiJson, ApiPath, ApiQuery, BAD_REQUEST, near_date},
    },
};
use axum::{Json, extract::State, http::StatusCode};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

/// Тело `PUT /api/students/{id}/price`; `null` стирает цену.
/// Поле обязательно: внешний `Option` отличает «поля нет» (400) от `null`.
#[derive(Deserialize)]
pub struct PriceBody {
    #[serde(default, deserialize_with = "double_option")]
    price: Option<Option<i64>>,
}

/// Присутствующий `null` — это `Some(None)`, а не `None`: иначе serde
/// не отличает «поля нет» от `null` (см. `PriceBody`).
fn double_option<'de, T, D>(de: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Deserialize::deserialize(de).map(Some)
}

#[derive(Serialize)]
pub struct PriceDto {
    price: Option<i64>,
}

/// Ответ `GET /api/students/{id}/payments`: цена, история и серии для формы.
#[derive(Serialize)]
pub struct StudentPayments {
    price: Option<i64>,
    payments: Vec<PaymentDto>,
    series: Vec<SeriesDto>,
}

/// Тело `POST /api/students/{id}/payments`; серия необязательна.
#[derive(Deserialize)]
pub struct NewPaymentBody {
    #[serde(default)]
    series_id: Option<i64>,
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
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<PriceBody>,
) -> Result<Json<PriceDto>, ApiError> {
    let price = body
        .price
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let price = payments::set_price(&state.db, id, price).await??;
    Ok(Json(PriceDto { price }))
}

pub async fn list(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<StudentPayments>, ApiError> {
    let Some(student) = state.db.student_by_id(id).await?.filter(|s| s.active) else {
        return Err(Refusal::NotFound(service::people::STUDENT_GONE).into());
    };
    let history = state.db.payments_for_student(student.id).await?;
    let series = payments::series(&state.config, &state.db, student.id).await?;
    Ok(Json(StudentPayments {
        price: student.price,
        payments: history.iter().map(|p| PaymentDto::new(&state.config, p)).collect(),
        series: series.into_iter().map(SeriesDto::from).collect(),
    }))
}

pub async fn create(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<NewPaymentBody>,
) -> Result<Json<PaymentDto>, ApiError> {
    near_date(state.config.now().date_naive(), body.due)?;
    let payment = payments::create(
        &state.config,
        &state.db,
        id,
        body.series_id,
        body.lessons,
        body.amount,
        body.due,
    )
    .await??;
    Ok(Json(PaymentDto::new(&state.config, &payment)))
}

pub async fn update(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<PatchBody>,
) -> Result<Json<PaymentDto>, ApiError> {
    if let Some(due) = body.due {
        near_date(state.config.now().date_naive(), due)?;
    }
    let patch = PaymentPatch {
        paid: body.paid,
        amount: body.amount,
        due: body.due,
        lessons: body.lessons,
    };
    let payment = payments::update(&state.config, &state.db, id, &patch).await??;
    Ok(Json(PaymentDto::new(&state.config, &payment)))
}

pub async fn remove(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    payments::remove(&state.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn stats(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiQuery(query): ApiQuery<StatsQuery>,
) -> Result<Json<StatsDto>, ApiError> {
    let raw = query
        .month
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let (year, month) =
        parse_month(&raw).ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let stats = payments::stats(&state.config, &state.db, year, month).await??;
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
        models::Who,
        service::{
            now_utc,
            payments::{BAD_AMOUNT, BAD_LESSONS, BAD_PRICE, PAYMENT_GONE, SERIES_GONE},
        },
        web::{
            auth::{NO_AUTH, TUTOR_ONLY},
            testing::{self, TUTOR_ID, iso, student, tomorrow},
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
            (StatusCode::OK, json!({"price": null, "payments": [], "series": []}))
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
                "lessons": 4, "amount": 6000, "due": "2026-12-15",
                "paid": false, "paid_at": null,
                "created_at": iso(config.local(stored.created_at))})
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
            .add_payment(ivan.id, None, 4, 6000, due(), now_utc(config))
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
        testing::student(&app.state.db, 42, "Иван").await;
        let routes: [(Method, &str, Option<Value>); 6] = [
            (Method::PUT, "/api/students/1/price", Some(json!({"price": 100}))),
            (Method::GET, "/api/students/1/payments", None),
            (
                Method::POST,
                "/api/students/1/payments",
                Some(json!({"lessons": 1, "amount": 100, "due": "2026-12-15"})),
            ),
            (Method::PUT, "/api/payments/1", Some(json!({"paid": true}))),
            (Method::DELETE, "/api/payments/1", None),
            (Method::GET, "/api/payments/stats?month=2026-11", None),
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
}