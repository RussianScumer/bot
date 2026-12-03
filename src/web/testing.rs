//! Общая обвязка тестов API: состояние на временной базе, подпись initData, вызов роутера.
use super::{AppState, auth};
use crate::{
    config::Config,
    db::Db,
    models::{InviteKind, Parent, Student, User, Who},
    service,
};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{NaiveDateTime, SubsecRound};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};
use teloxide::Bot;
use tower::ServiceExt;

pub const TOKEN: &str = "123456:test-token";
pub const TUTOR_ID: i64 = 1;
pub const FIRST_NAME: &str = "Анна";
pub const LAST_NAME: &str = "Петрова";
pub const CHANGED: &str = "Пока вы выбирали, часть времени заняли";
pub const BOT_USERNAME: &str = "tutor_test_bot";

pub struct TestApp {
    pub state: AppState,
    pub router: Router,
    db_path: PathBuf,
}

impl Drop for TestApp {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.db_path);
    }
}

pub fn config() -> Config {
    Config {
        id: TUTOR_ID,
        digest_time: None,
        timezone: chrono_tz::UTC,
        reminders: Vec::new(),
        payment_reminders: Vec::new(),
        homework_reminders: Vec::new(),
        day_start: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
        day_end: chrono::NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
        step_minutes: 60,
        lesson_minutes: 60,
        database_url: String::new(),
        webapp_url: Some(url::Url::parse("https://app.example.ru").unwrap()),
        site_url: Some(url::Url::parse("https://site.example.ru").unwrap()),
        http_addr: "0.0.0.0:8080".parse().unwrap(),
        webapp_dir: std::env::temp_dir().join("bot-test-web-nodir"),
        uploads_dir: std::env::temp_dir().join("bot-test-uploads"),
    }
}

/// Состояние и роутер на свежей базе; `name` у каждого теста свой.
pub async fn app(name: &str) -> TestApp {
    app_with_api(name, url::Url::parse("http://127.0.0.1:9/").unwrap()).await
}

/// То же, но Bot API по адресу `api`.
pub async fn app_with_api(name: &str, api: url::Url) -> TestApp {
    let db_path =
        std::env::temp_dir().join(format!("bot-test-webapi-{name}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db_path);
    let db = Db::connect(&format!("sqlite://{}", db_path.display()))
        .await
        .unwrap();
    let bot = Bot::new(TOKEN).set_api_url(api);
    let state = AppState {
        config: Arc::new(config()),
        db,
        bot,
    };
    let router = super::router(state.clone());
    TestApp {
        state,
        router,
        db_path,
    }
}

/// Поля в URL-кодировке плюс `hash`, посчитанный так же, как проверяет `auth::validate`.
pub fn sign(fields: &[(&str, &str)], token: &str) -> String {
    let mut sorted = fields.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let dcs = sorted
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let hash = hex::encode(hmac::Mac::finalize(auth::mac(token, &dcs)).into_bytes());
    let mut ser = url::form_urlencoded::Serializer::new(String::new());
    for (k, v) in fields {
        ser.append_pair(k, v);
    }
    ser.append_pair("hash", &hash);
    ser.finish()
}

/// Подпись полей виджета (без `hash`): ключ SHA256(bot_token), возвращается hex хеша.
pub fn sign_widget(fields: &[(&str, &str)], token: &str) -> String {
    let mut sorted = fields.to_vec();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let dcs = sorted
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    hex::encode(hmac::Mac::finalize(auth::mac_widget(token, &dcs)).into_bytes())
}

pub fn init_data(user_id: i64) -> String {
    let user = json!({"id": user_id, "first_name": FIRST_NAME, "last_name": LAST_NAME}).to_string();
    let now = chrono::Utc::now().timestamp().to_string();
    sign(
        &[
            ("query_id", "AAHtest"),
            ("user", &user),
            ("auth_date", &now),
        ],
        TOKEN,
    )
}

pub async fn call(
    app: &Router,
    method: Method,
    uri: &str,
    user_id: Option<i64>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, bytes) = call_raw(
        app,
        method,
        uri,
        user_id,
        body.as_ref().map(|_| "application/json"),
        body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
    )
    .await;
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

/// Запрос с произвольным телом: multipart-загрузки и отдача файлов.
pub async fn call_raw(
    app: &Router,
    method: Method,
    uri: &str,
    user_id: Option<i64>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(id) = user_id {
        request = request.header("authorization", format!("tma {}", init_data(id)));
    }
    if let Some(content_type) = content_type {
        request = request.header("content-type", content_type);
    }
    let request = request.body(Body::from(body)).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes)
}

/// Запрос с cookie вместо заголовка tma: браузерные сессии.
pub async fn call_cookie(
    app: &Router,
    method: Method,
    uri: &str,
    cookie: Option<&str>,
    content_type: Option<&str>,
    body: Vec<u8>,
) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    if let Some(content_type) = content_type {
        request = request.header("content-type", content_type);
    }
    let request = request.body(Body::from(body)).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    (parts.status, parts.headers, bytes)
}

/// Тело multipart с полями `question` и `file` — как шлёт загрузку webapp.
pub fn multipart_body(question: &str, filename: &str, mime: &str, bytes: &[u8]) -> (String, Vec<u8>) {
    let boundary = "----bot-test-boundary";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"question\"\r\n\r\n{question}\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

/// Тело multipart с полями `file` и необязательным `text` (подпись) —
/// как шлёт загрузку материалов/ДЗ/работ webapp.
pub fn upload_body(filename: &str, mime: &str, bytes: &[u8], text: Option<&str>) -> (String, Vec<u8>) {
    let boundary = "----bot-test-boundary";
    let mut body = Vec::new();
    if let Some(text) = text {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\n{text}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{filename}\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

pub async fn student(db: &Db, user_id: i64, name: &str) -> Student {
    db.upsert_user(&User {
        id: user_id,
        username: None,
        name: name.into(),
    })
    .await
    .unwrap();
    db.add_student(user_id, name, None).await.unwrap()
}

/// Активный родитель с Telegram id: приглашение kind=parent принимается сразу.
pub async fn parent(db: &Db, user_id: i64, name: &str) -> Parent {
    db.upsert_user(&User {
        id: user_id,
        username: None,
        name: name.into(),
    })
    .await
    .unwrap();
    let now = chrono::Utc::now().trunc_subsecs(0);
    let token = crate::invite::new_token();
    db.create_invite(
        &token,
        name,
        None,
        InviteKind::Parent,
        now,
        crate::invite::expires_at(now),
    )
    .await
    .unwrap();
    db.accept_parent_invite(&token, user_id, now).await.unwrap().unwrap()
}

pub fn tomorrow(config: &Config, h: u32) -> NaiveDateTime {
    config
        .now()
        .naive_local()
        .date()
        .succ_opt()
        .unwrap()
        .and_hms_opt(h, 0, 0)
        .unwrap()
}

pub async fn book(state: &AppState, who: Who, start: NaiveDateTime) -> i64 {
    service::booking::commit(&state.bot, &state.config, &state.db, who, start, 1, false)
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
        .id
}

pub fn iso(at: NaiveDateTime) -> String {
    at.format("%Y-%m-%dT%H:%M:%S").to_string()
}

pub fn lesson_ids(body: &Value) -> Vec<i64> {
    body["lesson_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().unwrap())
        .collect()
}

/// Поддельный Bot API на 127.0.0.1: getMe, getFile, отдача файлов и приём
/// sendMessage/sendDocument/sendPhoto; всё остальное — ошибка.
pub async fn telegram_stub() -> url::Url {
    async fn handler(uri: axum::http::Uri, body: axum::body::Bytes) -> Response {
        // Отдача файла: любой путь под /file/bot<token>/ — одни и те же байты.
        if uri.path().starts_with(&format!("/file/bot{TOKEN}/")) {
            return (
                [(header::CONTENT_TYPE, "application/octet-stream")],
                b"telegram-file-data".to_vec(),
            )
                .into_response();
        }
        let path = uri.path().to_ascii_lowercase();
        if path.ends_with("/getme") {
            axum::Json(json!({"ok": true, "result": {
                "id": 999,
                "is_bot": true,
                "first_name": "Бот",
                "username": BOT_USERNAME,
                "can_join_groups": false,
                "can_read_all_group_messages": false,
                "supports_inline_queries": false,
            }}))
            .into_response()
        } else if path.ends_with("/getfile") {
            let file_id = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v["file_id"].as_str().map(str::to_string));
            match file_id {
                Some(file_id) if !file_id.is_empty() => {
                    // «too-big» — файл больше лимита браузера, остальные — 18 байт.
                    let size = if file_id == "too-big" {
                        crate::storage::MAX_SIZE + 1
                    } else {
                        18
                    };
                    axum::Json(json!({"ok": true, "result": {
                        "file_id": file_id,
                        "file_unique_id": "stub-unique",
                        "file_size": size,
                        "file_path": format!("stub/{file_id}"),
                    }}))
                    .into_response()
                }
                _ => axum::Json(json!({"ok": false, "error_code": 400, "description": "Bad Request: stub"}))
                    .into_response(),
            }
        } else if path.ends_with("/sendmessage")
            || path.ends_with("/senddocument")
            || path.ends_with("/sendphoto")
        {
            // Минимальное Message: teloxide требует хотя бы одно поле медиа,
            // поэтому текст пустой строкой.
            axum::Json(json!({"ok": true, "result": {
                "message_id": 1,
                "date": 0,
                "chat": {"id": 1, "type": "private"},
                "text": "",
            }}))
            .into_response()
        } else {
            axum::Json(json!({"ok": false, "error_code": 400, "description": "Bad Request: stub"}))
                .into_response()
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(handler);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url::Url::parse(&format!("http://{addr}/")).unwrap()
}

/// Поддельный Bot API: принимает sendMessage и sendPhoto, записывает тела запросов
/// в журнал; остальное — ошибка. Образцы: telegram_stub выше и callback_stub в bot/flow.rs.
/// sendPhoto с файлом приходит multipart-ом (teloxide `InputFile::file`): поле `photo`
/// несёт текст `attach://<id>`, а сам файл — отдельная часть с именем `<id>` и
/// `filename` = имя файла на диске. Поля нормализуются в JSON-запись
/// `{chat_id, text: caption, reply_markup?, photo: имя файла}`, чтобы `sent` работал
/// единообразно для текста и фото.
pub async fn send_stub(log: Arc<Mutex<Vec<Value>>>) -> url::Url {
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let log = log.clone();
        async move {
            let path = request.uri().path().to_ascii_lowercase();
            if path.ends_with("/sendmessage") {
                let bytes =
                    axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap();
                let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                log.lock().unwrap().push(value);
                stub_message()
            } else if path.ends_with("/sendphoto") {
                use axum::extract::FromRequest;
                let mut multipart =
                    axum::extract::Multipart::from_request(request, &()).await.unwrap();
                let mut entry = serde_json::Map::new();
                let mut caption = String::new();
                // teloxide шлёт файл отдельной частью с именем-идентификатором,
                // а поле photo несёт ссылку attach://<id> на неё.
                let mut attach_id = String::new();
                while let Some(field) = multipart.next_field().await.unwrap() {
                    // Имя поля копируем: field.text() потребляет field, а borrow
                    // scrutinee match жил бы до конца ветки.
                    let name = field.name().unwrap_or("").to_string();
                    match name.as_str() {
                        "chat_id" => {
                            let id: i64 = field.text().await.unwrap().parse().unwrap();
                            entry.insert("chat_id".to_string(), json!(id));
                        }
                        "caption" => caption = field.text().await.unwrap(),
                        "reply_markup" => {
                            let value: Value =
                                serde_json::from_str(&field.text().await.unwrap()).unwrap();
                            entry.insert("reply_markup".to_string(), value);
                        }
                        "photo" => {
                            let value = field.text().await.unwrap();
                            if let Some(id) = value.strip_prefix("attach://") {
                                attach_id = id.to_string();
                            } else {
                                entry.insert("photo".to_string(), json!(value));
                            }
                        }
                        _ => {
                            // Файловая часть: её имя — идентификатор из attach://,
                            // а filename — имя файла на диске.
                            if !attach_id.is_empty() && name == attach_id {
                                entry.insert(
                                    "photo".to_string(),
                                    json!(field.file_name().unwrap_or("")),
                                );
                            }
                        }
                    }
                }
                entry.insert("text".to_string(), json!(caption));
                log.lock().unwrap().push(Value::Object(entry));
                stub_message()
            } else {
                axum::Json(
                    json!({"ok": false, "error_code": 400, "description": "Bad Request: stub"}),
                )
                .into_response()
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url::Url::parse(&format!("http://{addr}/")).unwrap()
}

/// Минимальный ответ Message для sendMessage/sendPhoto заглушки.
fn stub_message() -> Response {
    axum::Json(json!({"ok": true, "result": {
        "message_id": 1, "date": 0, "chat": {"id": 1, "type": "private"}, "text": "",
    }}))
    .into_response()
}

/// Отправленные сообщения как пары (chat_id, text), в порядке отправки.
pub fn sent(log: &Arc<Mutex<Vec<Value>>>) -> Vec<(i64, String)> {
    log.lock()
        .unwrap()
        .iter()
        .map(|v| {
            (
                v["chat_id"].as_i64().unwrap(),
                v["text"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}
