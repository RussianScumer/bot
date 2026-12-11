//! Реквизиты репетитора для оплаты: телефон и QR-файл. Чтение — любому
//! авторизованному, запись — только репетитору; файлы живут в сервисе.
use crate::{
    service::{Refusal, payments},
    storage,
    web::{
        auth::{Caller, Tutor},
        dto::PaymentDetailsDto,
        error::ApiError,
        extract::{ApiJson, BAD_REQUEST, double_option},
    },
};
use axum::{
    Json,
    body::Body,
    extract::Multipart,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tokio_util::io::ReaderStream;

use super::files::parse_upload;

/// Тело `PUT /api/payment-settings`; `null` стирает телефон.
/// Поле обязательно: внешний `Option` отличает «поля нет» (400) от `null`.
#[derive(Deserialize)]
pub struct PhoneBody {
    #[serde(default, deserialize_with = "double_option")]
    phone: Option<Option<String>>,
}

/// Ответ на загрузку QR: адрес отдачи файла.
#[derive(Serialize)]
pub struct QrDto {
    qr_url: Option<&'static str>,
}

/// Реквизиты оплаты: телефон и адрес QR; видны любому авторизованному.
pub async fn details(caller: Caller) -> Result<Json<PaymentDetailsDto>, ApiError> {
    Ok(Json(payments::details(&caller.db).await?.into()))
}

/// Телефон: обрезку и «пустой — null» делает сервис, маршрут передаёт как есть.
pub async fn set_phone(
    tutor: Tutor,
    ApiJson(body): ApiJson<PhoneBody>,
) -> Result<Json<PaymentDetailsDto>, ApiError> {
    let phone = body
        .phone
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.to_string()))?;
    let details = payments::set_phone(&tutor.db, phone.as_deref()).await?;
    Ok(Json(details.into()))
}

/// Загрузка QR: только картинка, заменяет старый файл (проверки и жизнь
/// файла — в сервисе). Подпись `text`, если прислали, игнорируется.
pub async fn upload_qr(
    tutor: Tutor,
    multipart: Multipart,
) -> Result<(StatusCode, Json<QrDto>), ApiError> {
    let (filename, mime, bytes, _caption) = parse_upload(multipart).await?;
    let details =
        payments::set_qr(&tutor.config, &tutor.db, &filename, &mime, &bytes).await??;
    Ok((StatusCode::CREATED, Json(QrDto { qr_url: details.qr_url })))
}

/// Убирает QR из строки и с диска; идемпотентно. Телефон не трогает.
pub async fn remove_qr(tutor: Tutor) -> Result<StatusCode, ApiError> {
    payments::remove_qr(&tutor.config, &tutor.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Отдача QR-файла: потоком с диска, любому авторизованному.
/// Нет QR или файла на диске — 404 «Файл не найден» (образец files::download).
pub async fn download_qr(caller: Caller) -> Result<Response, ApiError> {
    let settings = caller.db.payment_settings().await?;
    let Some(name) = settings.qr_path else {
        return Err(Refusal::NotFound("Файл не найден").into());
    };
    let path = storage::path(&caller.config.uploads_dir, &name);
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| Refusal::NotFound("Файл не найден"))?;
    let stream = ReaderStream::new(file);
    let mut response = Body::from_stream(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        settings
            .qr_mime
            .as_deref()
            .unwrap_or("application/octet-stream")
            .parse()
            .unwrap_or(header::HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        storage::content_disposition(settings.qr_filename.as_deref().unwrap_or("файл"))
            .parse()
            .unwrap_or(header::HeaderValue::from_static("attachment")),
    );
    headers.insert(header::CONTENT_LENGTH, settings.qr_size.unwrap_or(0).into());
    Ok(response)
}

#[cfg(test)]
mod tests {
    use crate::{
        storage,
        web::{
            auth::{NO_AUTH, STRANGER, TUTOR_ONLY},
            testing::{self, OTHER_TUTOR_ID, TUTOR_ID, parent, second_tutor, student, upload_body},
        },
    };
    use axum::{
        body::Bytes,
        http::{HeaderMap, Method, StatusCode},
    };
    use serde_json::{Value, json};

    const BAD: &str = "Неверный запрос";
    const QR: &str = "/api/payment-settings/qr";

    fn err(text: &str) -> Value {
        json!({"error": text})
    }

    async fn get(app: &testing::TestApp, uri: &str, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, uri, user, None).await
    }

    async fn put(
        app: &testing::TestApp,
        uri: &str,
        user: Option<i64>,
        body: Value,
    ) -> (StatusCode, Value) {
        testing::call(&app.router, Method::PUT, uri, user, Some(body)).await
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

    async fn download(
        app: &testing::TestApp,
        uri: &str,
        user: Option<i64>,
    ) -> (StatusCode, HeaderMap, Bytes) {
        testing::call_raw(&app.router, Method::GET, uri, user, None, Vec::new()).await
    }

    #[tokio::test]
    async fn phone_set_trim_clear() {
        let app = testing::app("payment-settings-phone").await;
        let state = &app.state;
        let uri = "/api/payment-settings";

        assert_eq!(
            get(&app, uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"phone": null, "qr_url": null}))
        );

        let trimmed = "+7 999 123-45-67";
        assert_eq!(
            put(
                &app,
                uri,
                Some(TUTOR_ID),
                json!({"phone": "  +7 999 123-45-67  "})
            )
            .await,
            (StatusCode::OK, json!({"phone": trimmed, "qr_url": null}))
        );
        assert_eq!(
            get(&app, uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"phone": trimmed, "qr_url": null}))
        );
        assert_eq!(
            state.db.payment_settings().await.unwrap().phone,
            Some(trimmed.to_string())
        );

        // Внутренние пробелы сохраняются.
        assert_eq!(
            put(
                &app,
                uri,
                Some(TUTOR_ID),
                json!({"phone": " +7 999 123 45 67 "})
            )
            .await,
            (
                StatusCode::OK,
                json!({"phone": "+7 999 123 45 67", "qr_url": null})
            )
        );

        // Только пробелы стирают телефон.
        assert_eq!(
            put(&app, uri, Some(TUTOR_ID), json!({"phone": "   "})).await,
            (StatusCode::OK, json!({"phone": null, "qr_url": null}))
        );
        assert_eq!(state.db.payment_settings().await.unwrap().phone, None);

        // null тоже стирает.
        put(&app, uri, Some(TUTOR_ID), json!({"phone": "+7 1"})).await;
        assert_eq!(
            put(&app, uri, Some(TUTOR_ID), json!({"phone": null})).await,
            (StatusCode::OK, json!({"phone": null, "qr_url": null}))
        );

        // Поле обязательно, кривой тип и пустое тело — 400.
        for body in [json!({}), json!({"phone": 5})] {
            assert_eq!(
                put(&app, uri, Some(TUTOR_ID), body).await,
                (StatusCode::BAD_REQUEST, err(BAD))
            );
        }
        assert_eq!(
            testing::call(&app.router, Method::PUT, uri, Some(TUTOR_ID), None).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn settings_roles() {
        let app = testing::app("payment-settings-roles").await;
        let state = &app.state;
        student(&state.db, 42, "Иван").await;
        parent(&state.db, 55, "Ольга").await;
        let uri = "/api/payment-settings";

        // Ученик, родитель и посторонний писать не могут.
        for user in [Some(42), Some(55), Some(777)] {
            assert_eq!(
                put(&app, uri, user, json!({"phone": "x"})).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
            assert_eq!(
                upload(
                    &app,
                    QR,
                    user,
                    upload_body("qr.png", "image/png", b"qr", None)
                )
                .await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
            assert_eq!(
                testing::call(&app.router, Method::DELETE, QR, user, None).await,
                (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
            );
        }

        // Без входа — 401.
        assert_eq!(
            put(&app, uri, None, json!({"phone": "x"})).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            upload(
                &app,
                QR,
                None,
                upload_body("qr.png", "image/png", b"qr", None)
            )
            .await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            testing::call(&app.router, Method::DELETE, QR, None, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );

        // Чтение открыто всем авторизованным ролям.
        for user in [Some(TUTOR_ID), Some(42), Some(55)] {
            assert_eq!(
                get(&app, uri, user).await,
                (StatusCode::OK, json!({"phone": null, "qr_url": null}))
            );
        }
        assert_eq!(
            get(&app, uri, Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(&app, uri, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            get(&app, QR, Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(&app, QR, None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );

        assert_eq!(
            state.db.payment_settings().await.unwrap(),
            crate::models::PaymentSettings::default()
        );
    }

    #[tokio::test]
    async fn qr_upload_replace_download() {
        let app = testing::app("payment-settings-qr").await;
        let (state, config) = (&app.state, &app.state.config);
        student(&state.db, 42, "Иван").await;
        parent(&state.db, 55, "Ольга").await;
        let uri = "/api/payment-settings";
        let phone = "+7 999 123-45-67";
        put(&app, uri, Some(TUTOR_ID), json!({"phone": phone})).await;

        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("qr.png", "image/png", b"qr-one", None)
            )
            .await,
            (StatusCode::CREATED, json!({"qr_url": QR}))
        );
        assert_eq!(
            get(&app, uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"phone": phone, "qr_url": QR}))
        );

        let row = state.db.payment_settings().await.unwrap();
        assert_eq!(row.qr_filename, Some("qr.png".into()));
        assert_eq!(row.qr_mime, Some("image/png".into()));
        assert_eq!(row.qr_size, Some(6));
        let old_path = row.qr_path.clone().unwrap();
        assert!(storage::path(&config.uploads_dir, &old_path).exists());

        let (status, headers, bytes) = download(&app, QR, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"qr-one");
        assert_eq!(headers["content-type"], "image/png");
        assert!(
            headers["content-disposition"]
                .to_str()
                .unwrap()
                .contains("filename*=UTF-8''")
        );
        assert_eq!(headers["content-length"], "6");

        // Любая авторизованная роль читает QR.
        for user in [Some(42), Some(55)] {
            let (status, _, bytes) = download(&app, QR, user).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(&bytes[..], b"qr-one");
        }

        // Замена: старый файл удаляется, новый отдаётся, телефон цел.
        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("qr2.jpg", "image/jpeg", b"qr-two-longer", None)
            )
            .await,
            (StatusCode::CREATED, json!({"qr_url": QR}))
        );
        let row = state.db.payment_settings().await.unwrap();
        assert!(!storage::path(&config.uploads_dir, &old_path).exists());
        let new_path = row.qr_path.unwrap();
        assert!(storage::path(&config.uploads_dir, &new_path).exists());

        let (status, headers, bytes) = download(&app, QR, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"qr-two-longer");
        assert_eq!(headers["content-type"], "image/jpeg");
        assert_eq!(headers["content-length"], "13");
        assert_eq!(
            get(&app, uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"phone": phone, "qr_url": QR}))
        );
    }

    #[tokio::test]
    async fn qr_upload_refusals() {
        let app = testing::app("payment-settings-qr-refusals").await;
        let state = &app.state;

        // QR — только картинка; pdf из whitelist хранилища не подходит.
        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("check.pdf", "application/pdf", b"%PDF", None)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::BAD_TYPE))
        );
        assert_eq!(state.db.payment_settings().await.unwrap().qr_path, None);

        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("x.html", "text/html", b"<html>", None)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::BAD_TYPE))
        );
        assert_eq!(state.db.payment_settings().await.unwrap().qr_path, None);

        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body(
                    "big.png",
                    "image/png",
                    &vec![0u8; storage::MAX_SIZE + 1],
                    None
                )
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::TOO_BIG))
        );
        assert_eq!(state.db.payment_settings().await.unwrap().qr_path, None);

        // Multipart без файла: только подпись.
        let boundary = "----bot-test-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nподпись\r\n--{boundary}--\r\n"
        );
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            QR,
            Some(TUTOR_ID),
            Some(&format!("multipart/form-data; boundary={boundary}")),
            body.into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(BAD));

        // После успешной загрузки отказ ничего не меняет.
        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("qr.png", "image/png", b"qr-ok", None)
            )
            .await,
            (StatusCode::CREATED, json!({"qr_url": QR}))
        );
        let row = state.db.payment_settings().await.unwrap();
        let name = row.qr_filename.clone().unwrap();
        let path = row.qr_path.unwrap();
        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("check.pdf", "application/pdf", b"%PDF", None)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::BAD_TYPE))
        );
        let row = state.db.payment_settings().await.unwrap();
        assert_eq!(row.qr_filename, Some(name));
        assert!(storage::path(&state.config.uploads_dir, &path).exists());
    }

    #[tokio::test]
    async fn qr_delete_and_absent() {
        let app = testing::app("payment-settings-qr-delete").await;
        let (state, config) = (&app.state, &app.state.config);
        let uri = "/api/payment-settings";

        let (status, _, bytes) = download(&app, QR, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );

        // Удаление без строки идемпотентно.
        assert_eq!(
            testing::call(&app.router, Method::DELETE, QR, Some(TUTOR_ID), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );

        let phone = "+7 999 000-00-00";
        put(&app, uri, Some(TUTOR_ID), json!({"phone": phone})).await;
        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("qr.png", "image/png", b"qr-del", None)
            )
            .await,
            (StatusCode::CREATED, json!({"qr_url": QR}))
        );
        let path = state.db.payment_settings().await.unwrap().qr_path.unwrap();

        assert_eq!(
            testing::call(&app.router, Method::DELETE, QR, Some(TUTOR_ID), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(!storage::path(&config.uploads_dir, &path).exists());
        let (status, _, bytes) = download(&app, QR, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );
        assert_eq!(
            get(&app, uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"phone": phone, "qr_url": null}))
        );
        let row = state.db.payment_settings().await.unwrap();
        assert_eq!(row.qr_path, None);
        assert_eq!(row.qr_filename, None);
        assert_eq!(row.qr_mime, None);
        assert_eq!(row.qr_size, None);
        assert_eq!(row.phone, Some(phone.to_string()));

        // Повторное удаление — снова 204.
        assert_eq!(
            testing::call(&app.router, Method::DELETE, QR, Some(TUTOR_ID), None).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
    }

    /// Реквизиты каждого кабинета читаются и меняются только в нём: второй
    /// репетитор не видит телефон и QR первого, а его удаление чужой файл не
    /// трогает.
    #[tokio::test]
    async fn two_tutors_payment_settings_are_separate() {
        let app = testing::app("payment-settings-two-tutors").await;
        let other = second_tutor(&app).await;
        let uri = "/api/payment-settings";

        assert_eq!(
            put(&app, uri, Some(TUTOR_ID), json!({"phone": "+7 111"})).await,
            (StatusCode::OK, json!({"phone": "+7 111", "qr_url": null}))
        );
        assert_eq!(
            get(&app, uri, Some(other)).await,
            (StatusCode::OK, json!({"phone": null, "qr_url": null}))
        );
        assert_eq!(
            put(&app, uri, Some(other), json!({"phone": "+7 222"})).await,
            (StatusCode::OK, json!({"phone": "+7 222", "qr_url": null}))
        );
        assert_eq!(
            get(&app, uri, Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"phone": "+7 111", "qr_url": null}))
        );

        // Ученик второго кабинета читает реквизиты своего кабинета.
        student(&app.state.db.scoped(other), 66, "Маша").await;
        assert_eq!(
            get(&app, uri, Some(66)).await,
            (StatusCode::OK, json!({"phone": "+7 222", "qr_url": null}))
        );

        assert_eq!(
            upload(
                &app,
                QR,
                Some(TUTOR_ID),
                upload_body("qr.png", "image/png", b"qr-one", None)
            )
            .await,
            (StatusCode::CREATED, json!({"qr_url": QR}))
        );
        assert_eq!(
            download(&app, QR, Some(TUTOR_ID)).await.0,
            StatusCode::OK
        );
        assert_eq!(
            download(&app, QR, Some(other)).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            testing::call(&app.router, Method::DELETE, QR, Some(other), None)
                .await
                .0,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            download(&app, QR, Some(TUTOR_ID)).await.0,
            StatusCode::OK
        );

        assert_eq!(
            app.state
                .db
                .scoped(TUTOR_ID)
                .payment_settings()
                .await
                .unwrap()
                .phone,
            Some("+7 111".to_string())
        );
        assert_eq!(
            app.state
                .db
                .scoped(OTHER_TUTOR_ID)
                .payment_settings()
                .await
                .unwrap()
                .phone,
            Some("+7 222".to_string())
        );
    }
}
