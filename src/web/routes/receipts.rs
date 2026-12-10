//! Чеки об оплате счёта: загрузка учеником и родителем (первая запись родителя),
//! список репетитору и отдача файла участникам счёта. Проверки и жизнь файла —
//! в сервисе; здесь права вызывающего и форма ответов.
use crate::{
    bot::role::Role,
    config::Config,
    models::{PaymentReceipt, ReceiptRole},
    service::{Refusal, payments},
    storage,
    web::{
        AppState,
        auth::{self, Caller, ReceiptCaller, Tutor},
        error::ApiError,
        extract::ApiPath,
    },
};
use axum::{
    Json,
    body::Body,
    extract::{Multipart, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::NaiveDateTime;
use serde::Serialize;
use tokio_util::io::ReaderStream;

use super::files::parse_upload;

/// Ответ на загрузку чека: id строки и адрес отдачи файла.
#[derive(Serialize)]
pub struct ReceiptAdded {
    id: i64,
    url: String,
}

/// Чек в списке репетитора; время — в местном поясе репетитора.
#[derive(Serialize)]
pub struct ReceiptDto {
    id: i64,
    filename: String,
    mime: String,
    size: i64,
    url: String,
    uploader_role: ReceiptRole,
    created_at: NaiveDateTime,
}

impl ReceiptDto {
    fn new(config: &Config, receipt: &PaymentReceipt) -> Self {
        ReceiptDto {
            id: receipt.id,
            filename: receipt.filename.clone(),
            mime: receipt.mime.clone(),
            size: receipt.size,
            url: format!("/api/receipts/{}/file", receipt.id),
            uploader_role: receipt.uploader_role,
            created_at: config.local(receipt.created_at),
        }
    }
}

#[derive(Serialize)]
pub struct Receipts {
    receipts: Vec<ReceiptDto>,
}

/// Загрузка чека: ученик — на свой счёт, родитель — на счёт своего ребёнка
/// (проверка связи до сервиса, чужой/отсутствующий счёт — 404 PAYMENT_GONE).
/// Mime, размер и жизнь файла — в сервисе; подпись `text` игнорируется.
pub async fn upload(
    State(state): State<AppState>,
    caller: ReceiptCaller,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<ReceiptAdded>), ApiError> {
    let (filename, mime, bytes, _caption) = parse_upload(multipart).await?;
    let (student, role, uploader_id) = match &caller.role {
        Role::Student(student) => {
            let uploader_id = student.user_id;
            (student.clone(), ReceiptRole::Student, uploader_id)
        }
        Role::Parent(parent) => {
            // Счёт должен принадлежать активному привязанному ребёнку; чужой
            // выглядит как отсутствующий (item 11), текст — PAYMENT_GONE.
            let Some(payment) = caller.db.payment_by_id(id).await? else {
                return Err(Refusal::NotFound(payments::PAYMENT_GONE).into());
            };
            let student = caller
                .db
                .children_of_parent(parent.id)
                .await?
                .into_iter()
                .find(|s| s.id == payment.student_id)
                .ok_or_else(|| Refusal::NotFound(payments::PAYMENT_GONE))?;
            (student, ReceiptRole::Parent, parent.user_id)
        }
        // ReceiptCaller не пропускает другие роли.
        Role::Tutor | Role::Stranger => {
            return Err(ApiError::Forbidden(auth::RECEIPT_UPLOAD_ONLY));
        }
    };
    let receipt = payments::upload_receipt(
        &state.bot,
        &caller.config,
        &caller.db,
        &student,
        id,
        role,
        uploader_id,
        &filename,
        &mime,
        &bytes,
    )
    .await??;
    Ok((
        StatusCode::CREATED,
        Json(ReceiptAdded {
            id: receipt.id,
            url: format!("/api/receipts/{}/file", receipt.id),
        }),
    ))
}

/// Чеки счёта, новые сверху. Только репетитор; существования счёта не проверяем —
/// у отсутствующего счёта чеков нет (пустой список).
pub async fn list(tutor: Tutor, ApiPath(id): ApiPath<i64>) -> Result<Json<Receipts>, ApiError> {
    let receipts = tutor.db.receipts_for_payment(id).await?;
    Ok(Json(Receipts {
        receipts: receipts.iter().map(|r| ReceiptDto::new(&tutor.config, r)).collect(),
    }))
}

/// Отдача файла чека потоком с диска: репетитору, ученику счёта и активным
/// родителям этого ученика; роль перепроверяется на каждый запрос. Всем
/// остальным, как и при отсутствии файла, — 404 «Файл не найден» (образец
/// files::download / payment_settings::download_qr).
pub async fn download(caller: Caller, ApiPath(id): ApiPath<i64>) -> Result<Response, ApiError> {
    let Some(receipt) = caller.db.receipt_by_id(id).await? else {
        return Err(Refusal::NotFound("Файл не найден").into());
    };
    let Some(payment) = caller.db.payment_by_id(receipt.payment_id).await? else {
        return Err(Refusal::NotFound("Файл не найден").into());
    };
    let allowed = match &caller.role {
        Role::Tutor => true,
        Role::Student(student) => student.id == payment.student_id,
        Role::Parent(parent) => caller
            .db
            .parents_of_student(payment.student_id)
            .await?
            .contains(&parent.user_id),
        Role::Stranger => false, // Caller не пропускает посторонних
    };
    if !allowed {
        return Err(Refusal::NotFound("Файл не найден").into());
    }
    let path = storage::path(&caller.config.uploads_dir, &receipt.path);
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| Refusal::NotFound("Файл не найден"))?;
    let stream = ReaderStream::new(file);
    let mut response = Body::from_stream(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        receipt
            .mime
            .parse()
            .unwrap_or(header::HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        storage::content_disposition(&receipt.filename)
            .parse()
            .unwrap_or(header::HeaderValue::from_static("attachment")),
    );
    headers.insert(header::CONTENT_LENGTH, receipt.size.into());
    Ok(response)
}

#[cfg(test)]
mod tests {
    use crate::{
        db::PaymentPatch,
        models::ReceiptRole,
        service::{now_utc, payments::PAYMENT_GONE},
        storage,
        web::{
            auth::{NO_AUTH, RECEIPT_UPLOAD_ONLY, STRANGER, TUTOR_ONLY},
            testing::{self, TUTOR_ID, iso, parent, second_tutor, student, upload_body},
        },
    };
    use axum::{
        body::Bytes,
        http::{HeaderMap, Method, StatusCode},
    };
    use chrono::TimeDelta;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    const BAD: &str = "Неверный запрос";

    fn err(text: &str) -> Value {
        json!({"error": text})
    }

    async fn upload(
        app: &testing::TestApp,
        uri: &str,
        user: Option<i64>,
        body: (String, Vec<u8>),
    ) -> (StatusCode, Value) {
        let (content_type, bytes) = body;
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            uri,
            user,
            Some(&content_type),
            bytes,
        )
        .await;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    }

    async fn get(app: &testing::TestApp, uri: &str, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, uri, user, None).await
    }

    async fn download(
        app: &testing::TestApp,
        uri: &str,
        user: Option<i64>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        testing::call_raw(&app.router, Method::GET, uri, user, None, Vec::new()).await
    }

    #[tokio::test]
    async fn receipt_upload_student_notifies() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("receipts-student", testing::send_stub(log.clone()).await)
                .await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let uri = format!("/api/payments/{}/receipts", p.id);

        let (status, body) = upload(
            &app,
            &uri,
            Some(42),
            upload_body("чек.png", "image/png", b"receipt-one", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let rid = body["id"].as_i64().unwrap();
        assert_eq!(body, json!({"id": rid, "url": format!("/api/receipts/{rid}/file")}));

        // Строка чека: как в базе, файл — на диске под случайным именем.
        let r = state.db.receipt_by_id(rid).await.unwrap().unwrap();
        assert_eq!(r.payment_id, p.id);
        assert_eq!(r.filename, "чек.png");
        assert_eq!(r.mime, "image/png");
        assert_eq!(r.size, 11);
        assert_eq!(r.uploader_role, ReceiptRole::Student);
        assert_eq!(r.uploader_id, 42);
        assert_eq!(r.path.len(), 32);
        assert_eq!(r.created_at.timestamp_subsec_nanos(), 0);
        assert_eq!(
            std::fs::read(storage::path(&config.uploads_dir, &r.path)).unwrap(),
            b"receipt-one"
        );

        // Загрузка не отмечает счёт оплаченным и не пишет журнал.
        let paid = state.db.payment_by_id(p.id).await.unwrap().unwrap();
        assert!(!paid.paid);
        assert_eq!(paid.paid_at, None);
        assert!(state.db.consumptions_for_student(ivan.id).await.unwrap().is_empty());
        assert_eq!(state.db.receipt_count(p.id).await.unwrap(), 1);

        // Репетитору — одно сообщение; кнопка ведёт на оплаты ученика (слэш перед #).
        assert_eq!(
            testing::sent(&log),
            vec![(
                TUTOR_ID,
                "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил ученик)".to_string()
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

        // Чеков можно несколько: второй pdf и второе сообщение.
        let (status, _) = upload(
            &app,
            &uri,
            Some(42),
            upload_body("check2.pdf", "application/pdf", b"second-receipt", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(state.db.receipt_count(p.id).await.unwrap(), 2);
        assert_eq!(
            testing::sent(&log),
            vec![
                (
                    TUTOR_ID,
                    "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил ученик)".to_string()
                ),
                (
                    TUTOR_ID,
                    "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил ученик)".to_string()
                ),
            ]
        );

        // Оплаченный счёт тоже принимает чек и не меняет paid_at.
        state
            .db
            .update_payment(
                p.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                now_utc(config),
            )
            .await
            .unwrap();
        let paid_at = state.db.payment_by_id(p.id).await.unwrap().unwrap().paid_at;
        assert!(paid_at.is_some());
        let (status, _) = upload(
            &app,
            &uri,
            Some(42),
            upload_body("check3.png", "image/png", b"third-receipt", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            state.db.payment_by_id(p.id).await.unwrap().unwrap().paid_at,
            paid_at
        );
        assert_eq!(state.db.receipt_count(p.id).await.unwrap(), 3);
        assert_eq!(testing::sent(&log).len(), 3);
    }

    #[tokio::test]
    async fn receipt_upload_parent_ownership() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("receipts-parent", testing::send_stub(log.clone()).await)
                .await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        let nina = parent(&state.db, 57, "Нина").await;
        let pavel = parent(&state.db, 58, "Павел").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.link_child(nina.id, maria.id).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let pi = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let pm = state
            .db
            .add_payment(maria.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        let uri = |id: i64| format!("/api/payments/{id}/receipts");

        // Привязанный родитель загружает чек на счёт своего ребёнка.
        let (status, body) = upload(
            &app,
            &uri(pi.id),
            Some(55),
            upload_body("чек.pdf", "application/pdf", b"%PDF-parent", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let rid = body["id"].as_i64().unwrap();
        let r = state.db.receipt_by_id(rid).await.unwrap().unwrap();
        assert_eq!(r.uploader_role, ReceiptRole::Parent);
        assert_eq!(r.uploader_id, 55);
        assert_eq!(r.mime, "application/pdf");
        assert_eq!(
            testing::sent(&log),
            vec![(
                TUTOR_ID,
                "🧾 Иван: получен чек об оплате на 6000 ₽ (загрузил родитель)".to_string()
            )]
        );

        // Чужой счёт, чужой ребёнок, непривязанный родитель и несуществующий счёт —
        // одинаковый 404 PAYMENT_GONE.
        let png = || upload_body("чек.png", "image/png", b"refused", None);
        assert_eq!(
            upload(&app, &uri(pm.id), Some(55), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(
            upload(&app, &uri(pi.id), Some(57), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(
            upload(&app, &uri(pi.id), Some(pavel.user_id), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(
            upload(&app, &uri(999), Some(55), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(state.db.receipt_count(pm.id).await.unwrap(), 0);
        assert_eq!(testing::sent(&log).len(), 1);

        // Связь перепроверяется на каждый запрос.
        state.db.unlink_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(
            upload(&app, &uri(pi.id), Some(55), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let (status, _) = upload(&app, &uri(pi.id), Some(55), png()).await;
        assert_eq!(status, StatusCode::CREATED);

        // Неактивный ребёнок выпадает из children_of_parent.
        state.db.deactivate_student(42).await.unwrap();
        assert_eq!(
            upload(&app, &uri(pi.id), Some(55), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );

        // Неактивный родитель — посторонний для ReceiptCaller.
        state.db.deactivate_parent(55).await.unwrap();
        assert_eq!(
            upload(&app, &uri(pi.id), Some(55), png()).await,
            (StatusCode::FORBIDDEN, err(RECEIPT_UPLOAD_ONLY))
        );
    }

    #[tokio::test]
    async fn receipt_upload_roles_and_guards() {
        let app = testing::app("receipts-guards").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let pm = state
            .db
            .add_payment(maria.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        let uri = format!("/api/payments/{}/receipts", p.id);
        let png = || upload_body("чек.png", "image/png", b"receipt", None);

        // Репетитор и посторонний — свой отказ; без входа — 401.
        assert_eq!(
            upload(&app, &uri, Some(TUTOR_ID), png()).await,
            (StatusCode::FORBIDDEN, err(RECEIPT_UPLOAD_ONLY))
        );
        assert_eq!(
            upload(&app, &uri, Some(777), png()).await,
            (StatusCode::FORBIDDEN, err(RECEIPT_UPLOAD_ONLY))
        );
        assert_eq!(
            upload(&app, &uri, None, png()).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );

        // Office/zip из whitelist storage и html чеком не являются.
        for mime in ["application/msword", "application/zip", "text/html"] {
            assert_eq!(
                upload(&app, &uri, Some(42), upload_body("чек", mime, b"x", None)).await,
                (StatusCode::UNPROCESSABLE_ENTITY, err(storage::BAD_TYPE)),
                "{mime}"
            );
        }

        // PDF разрешён.
        let (status, body) = upload(
            &app,
            &uri,
            Some(42),
            upload_body("check.pdf", "application/pdf", b"%PDF-ok", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let pdf_id = body["id"].as_i64().unwrap();
        assert_eq!(
            body,
            json!({"id": pdf_id, "url": format!("/api/receipts/{pdf_id}/file")})
        );

        // Файл больше лимита проходит слой тела и отсекается сервисом.
        assert_eq!(
            upload(
                &app,
                &uri,
                Some(42),
                upload_body("big.png", "image/png", &vec![0u8; storage::MAX_SIZE + 1], None)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::TOO_BIG))
        );

        // Multipart без файла: только подпись.
        let boundary = "----bot-test-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nподпись\r\n--{boundary}--\r\n"
        );
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            &uri,
            Some(42),
            Some(&format!("multipart/form-data; boundary={boundary}")),
            body.into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(BAD));
        assert_eq!(
            upload(&app, "/api/payments/abc/receipts", Some(42), png()).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );

        // Отсутствующий и чужой счёт не раскрывают себя.
        assert_eq!(
            upload(&app, "/api/payments/999/receipts", Some(42), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        assert_eq!(
            upload(&app, &format!("/api/payments/{}/receipts", pm.id), Some(42), png()).await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );
        // Принадлежность счёта проверяется раньше mime.
        assert_eq!(
            upload(
                &app,
                &format!("/api/payments/{}/receipts", pm.id),
                Some(42),
                upload_body("x.html", "text/html", b"<html>", None)
            )
            .await,
            (StatusCode::NOT_FOUND, err(PAYMENT_GONE))
        );

        // Пустое имя файла сохраняется как «файл».
        let (status, body) =
            upload(&app, &uri, Some(42), upload_body("   ", "image/png", b"x", None)).await;
        assert_eq!(status, StatusCode::CREATED);
        let empty_id = body["id"].as_i64().unwrap();
        let row = state.db.receipt_by_id(empty_id).await.unwrap().unwrap();
        assert_eq!(row.filename, "файл");
        assert_eq!(state.db.receipt_count(p.id).await.unwrap(), 2);
        assert_eq!(state.db.receipt_count(pm.id).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn receipt_list_tutor_only() {
        let app = testing::app("receipts-list").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let t0 = now_utc(config);
        let r1 = state
            .db
            .add_receipt(
                p.id,
                "rand1",
                "check.png",
                "image/png",
                10,
                ReceiptRole::Student,
                ivan.user_id,
                t0,
            )
            .await
            .unwrap();
        let r2 = state
            .db
            .add_receipt(
                p.id,
                "rand2",
                "check2.pdf",
                "application/pdf",
                20,
                ReceiptRole::Parent,
                olga.user_id,
                t0 + TimeDelta::hours(1),
            )
            .await
            .unwrap();

        // Новые сверху, время в местном поясе, роль строкой.
        assert_eq!(
            get(&app, &format!("/api/payments/{}/receipts", p.id), Some(TUTOR_ID)).await,
            (
                StatusCode::OK,
                json!({"receipts": [
                    {"id": r2.id, "filename": "check2.pdf", "mime": "application/pdf",
                     "size": 20, "url": format!("/api/receipts/{}/file", r2.id),
                     "uploader_role": "parent",
                     "created_at": iso(config.local(r2.created_at))},
                    {"id": r1.id, "filename": "check.png", "mime": "image/png",
                     "size": 10, "url": format!("/api/receipts/{}/file", r1.id),
                     "uploader_role": "student",
                     "created_at": iso(config.local(r1.created_at))},
                ]})
            )
        );

        // Счёт без чеков и несуществующий счёт — пустой список (нет проверки).
        let p2 = state
            .db
            .add_payment(ivan.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();
        for id in [p2.id, 999] {
            assert_eq!(
                get(&app, &format!("/api/payments/{id}/receipts"), Some(TUTOR_ID)).await,
                (StatusCode::OK, json!({"receipts": []})),
                "{id}"
            );
        }

        // Только репетитор.
        for user in [Some(42), Some(55), Some(777)] {
            assert_eq!(
                get(&app, &format!("/api/payments/{}/receipts", p.id), user).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
        }
        assert_eq!(
            get(&app, &format!("/api/payments/{}/receipts", p.id), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            get(&app, "/api/payments/abc/receipts", Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn receipt_download_permissions() {
        let app = testing::app("receipts-download").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let maria = student(&state.db, 43, "Мария").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        let nina = parent(&state.db, 57, "Нина").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.link_child(nina.id, maria.id).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p = state
            .db
            .add_payment(ivan.id, None, None, 4, 6000, due, now_utc(config))
            .await
            .unwrap();
        let pm = state
            .db
            .add_payment(maria.id, None, None, 1, 1500, due, now_utc(config))
            .await
            .unwrap();

        // Настоящие файлы на диске: у Ивана и у Марии.
        let (status, body) = upload(
            &app,
            &format!("/api/payments/{}/receipts", p.id),
            Some(42),
            upload_body("чек.png", "image/png", b"receipt-data", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let rid = body["id"].as_i64().unwrap();
        let (status, body) = upload(
            &app,
            &format!("/api/payments/{}/receipts", pm.id),
            Some(43),
            upload_body("чужой.png", "image/png", b"foreign-data", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let frid = body["id"].as_i64().unwrap();
        let uri = format!("/api/receipts/{rid}/file");

        // Репетитор: байты и заголовки как у files::download.
        let (status, headers, bytes) = download(&app, &uri, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"receipt-data");
        assert_eq!(headers["content-type"], "image/png");
        assert!(
            headers["content-disposition"]
                .to_str()
                .unwrap()
                .contains("filename*=UTF-8''")
        );
        assert_eq!(headers["content-length"], "12");

        // Ученик счёта и его активный родитель читают тот же файл.
        for user in [Some(42), Some(55)] {
            let (status, _, bytes) = download(&app, &uri, user).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(&bytes[..], b"receipt-data");
        }

        // Чужой ученик и чужой родитель — 404, посторонний — 403, без входа — 401.
        for user in [Some(43), Some(57)] {
            let (status, _, bytes) = download(&app, &uri, user).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{user:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                err("Файл не найден")
            );
        }
        let (status, _, bytes) = download(&app, &uri, Some(777)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(STRANGER));
        let (status, _, bytes) = download(&app, &uri, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(NO_AUTH));

        // Отсутствующий чек и битый путь.
        let (status, _, bytes) = download(&app, "/api/receipts/999/file", Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );
        let (status, _, bytes) = download(&app, "/api/receipts/abc/file", Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(BAD));

        // Чужой чек: родителю 404, репетитору 200.
        let (status, _, bytes) =
            download(&app, &format!("/api/receipts/{frid}/file"), Some(55)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );
        assert_eq!(
            download(&app, &format!("/api/receipts/{frid}/file"), Some(TUTOR_ID)).await.0,
            StatusCode::OK
        );

        // Права перепроверяются на каждый запрос; деактивация закрывает доступ.
        state.db.unlink_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(
            download(&app, &uri, Some(55)).await.0,
            StatusCode::NOT_FOUND
        );
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(download(&app, &uri, Some(55)).await.0, StatusCode::OK);
        state.db.deactivate_parent(55).await.unwrap();
        let (status, _, bytes) = download(&app, &uri, Some(55)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(STRANGER));

        // Пропавший с диска файл — тот же 404.
        let r = state.db.receipt_by_id(rid).await.unwrap().unwrap();
        storage::remove(&config.uploads_dir, &r.path).await.unwrap();
        let (status, _, bytes) = download(&app, &uri, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );
    }

    #[tokio::test]
    async fn receipt_upload_cannot_cross_tutor() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app = testing::app_with_api(
            "receipts-two-tutors",
            testing::send_stub(log.clone()).await,
        )
        .await;
        let other = second_tutor(&app).await;
        let a = app.state.db.scoped(TUTOR_ID);
        let b = app.state.db.scoped(other);
        let ivan = student(&a, 42, "Иван").await;
        let olga = parent(&a, 55, "Ольга").await;
        a.link_child(olga.id, ivan.id).await.unwrap();
        let boy = student(&b, 77, "Чужой").await;
        let vera = parent(&b, 66, "Вера").await;
        b.link_child(vera.id, boy.id).await.unwrap();
        let config_b = app.state.configs.get(&b).await.unwrap();
        let due = chrono::NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        let p = b
            .add_payment(boy.id, None, None, 1, 500, due, now_utc(&config_b))
            .await
            .unwrap();
        let uri = format!("/api/payments/{}/receipts", p.id);
        let file = |rid: i64| format!("/api/receipts/{rid}/file");

        // Ученик B загружает чек на свой счёт; уведомление идёт репетитору B.
        let (status, body) = upload(
            &app,
            &uri,
            Some(77),
            upload_body("чек.png", "image/png", b"receipt", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let rid = body["id"].as_i64().unwrap();
        assert_eq!(
            testing::sent(&log),
            vec![(
                other,
                "🧾 Чужой: получен чек об оплате на 500 ₽ (загрузил ученик)".to_string()
            )]
        );

        // Список чеков не проверяет существование счёта: чужой счёт для
        // репетитора A выглядит как отсутствующий — пустой список.
        assert_eq!(
            get(&app, &uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"receipts": []}))
        );
        assert_eq!(
            get(&app, &uri, Some(TUTOR_ID)).await,
            get(&app, "/api/payments/999999/receipts", Some(TUTOR_ID)).await
        );
        // Владелец счёта видит чек в своём списке.
        let (status, list) = get(&app, &uri, Some(other)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            list["receipts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["id"] == rid),
            "{list}"
        );

        // Чужой чек для репетитора A, ученика A и родителя A — тот же 404,
        // что у несуществующего файла; родитель B читает байты.
        for user in [TUTOR_ID, 42, 55] {
            let foreign = download(&app, &file(rid), Some(user)).await;
            let absent = download(&app, "/api/receipts/999999/file", Some(user)).await;
            assert_eq!(foreign.0, StatusCode::NOT_FOUND, "{user}");
            assert_eq!(
                serde_json::from_slice::<Value>(&foreign.2).unwrap(),
                err("Файл не найден"),
                "{user}"
            );
            assert_eq!((foreign.0, foreign.2), (absent.0, absent.2), "{user}");
        }
        let (status, _, bytes) = download(&app, &file(rid), Some(66)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"receipt");

        // Загрузка на чужой счёт: у ученика A и родителя A тот же 404, что у
        // несуществующего счёта; родитель B загружает и уведомляет репетитора B.
        let png = || upload_body("чек.png", "image/png", b"refused", None);
        for user in [42, 55] {
            let foreign = upload(&app, &uri, Some(user), png()).await;
            let absent = upload(&app, "/api/payments/999999/receipts", Some(user), png()).await;
            assert_eq!(
                foreign,
                (StatusCode::NOT_FOUND, err(PAYMENT_GONE)),
                "{user}"
            );
            assert_eq!(foreign, absent, "{user}");
        }
        let (status, _) = upload(&app, &uri, Some(66), png()).await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(
            testing::sent(&log),
            vec![
                (
                    other,
                    "🧾 Чужой: получен чек об оплате на 500 ₽ (загрузил ученик)".to_string()
                ),
                (
                    other,
                    "🧾 Чужой: получен чек об оплате на 500 ₽ (загрузил родитель)".to_string()
                ),
            ]
        );
    }
}