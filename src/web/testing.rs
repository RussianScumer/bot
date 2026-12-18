//! Общая обвязка тестов API: состояние на временной базе, подпись initData, вызов роутера.
use super::{AppState, auth};
use crate::{
    config::{BehaviorSettings, Config, Configs},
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
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, Once, RwLock},
};
use teloxide::Bot;
use tower::ServiceExt;

static CAPTURED_LOGS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LOG_CAPTURE: Once = Once::new();

struct CaptureLogger;

impl log::Log for CaptureLogger {
    fn enabled(&self, _metadata: &log::Metadata<'_>) -> bool {
        true
    }

    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            CAPTURED_LOGS
                .lock()
                .unwrap()
                .push(format!("{}", record.args()));
        }
    }

    fn flush(&self) {}
}

static LOGGER: CaptureLogger = CaptureLogger;

/// Один глобальный перехватчик логов для тестовых проверок отсутствия токенов.
pub fn install_log_capture() {
    LOG_CAPTURE.call_once(|| {
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Trace);
    });
}

/// Все записанные с момента установки перехватчика строки логов.
pub fn captured_logs() -> Vec<String> {
    CAPTURED_LOGS.lock().unwrap().clone()
}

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
        behavior: RwLock::new(BehaviorSettings::test_default()),
        id: TUTOR_ID,
        database_url: String::new(),
        webapp_url: Some(url::Url::parse("https://app.example.ru").unwrap()),
        site_url: Some(url::Url::parse("https://site.example.ru").unwrap()),
        http_addr: "0.0.0.0:8080".parse().unwrap(),
        webapp_dir: std::env::temp_dir().join("bot-test-web-nodir"),
        uploads_dir: std::env::temp_dir().join("bot-test-uploads"),
        lesson_file_max_mb: 50,
        fcm_service_account: None,
        trusted_proxies: crate::config::default_trusted_proxies(),
    }
}

/// Состояние и роутер на свежей базе; `name` у каждого теста свой.
pub async fn app(name: &str) -> TestApp {
    app_with_api(name, url::Url::parse("http://127.0.0.1:9/").unwrap()).await
}

/// Приложение с меньшим пределом файла материала: отказ проверяется без
/// настоящих 50 МиБ. Папка загрузок у приложения своя, чтобы искать в ней сирот.
pub async fn app_with_limit(name: &str, lesson_file_max_mb: u64) -> TestApp {
    let uploads_dir =
        std::env::temp_dir().join(format!("bot-test-uploads-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&uploads_dir);
    let config = Config {
        lesson_file_max_mb,
        uploads_dir,
        ..config()
    };
    app_with_config(
        name,
        url::Url::parse("http://127.0.0.1:9/").unwrap(),
        config,
        false,
    )
    .await
}

/// То же, но Bot API по адресу `api`.
pub async fn app_with_api(name: &str, api: url::Url) -> TestApp {
    app_with_config(name, api, config(), false).await
}

/// Приложение с открытой регистрацией: так проверяется состояние «вошёл по
/// подписи Telegram, кабинета ещё нет».
pub async fn app_with_registration(name: &str) -> TestApp {
    app_with_config(
        name,
        url::Url::parse("http://127.0.0.1:9/").unwrap(),
        config(),
        true,
    )
    .await
}

/// То же, но env-умолчания уже непустые: seed нового кабинета должен читаться
/// обратно `Configs::get`, как в бою с дефолтными списками напоминаний.
pub async fn app_with_registration_lists(name: &str) -> TestApp {
    let config = Config {
        behavior: RwLock::new(BehaviorSettings {
            reminders: vec![5, 30, 1440],
            payment_reminders: vec![1, 3],
            homework_reminders: vec![3, 24],
            ..BehaviorSettings::test_default()
        }),
        ..config()
    };
    app_with_config(
        name,
        url::Url::parse("http://127.0.0.1:9/").unwrap(),
        config,
        true,
    )
    .await
}

async fn app_with_config(
    name: &str,
    api: url::Url,
    config: Config,
    registration_open: bool,
) -> TestApp {
    let db_path =
        std::env::temp_dir().join(format!("bot-test-webapi-{name}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&db_path);
    let db = Db::connect(&format!("sqlite://{}", db_path.display()))
        .await
        .unwrap();
    // Обвязка сеет единственный активный кабинет `TUTOR_ID`: без него tma-запросы
    // и прежние сессии без кабинета не резолвятся, а `sessions.tutor_id` не имеет
    // внешнего ключа. Существующая строка пользователя не меняется; при её
    // отсутствии вставляется «Мой кабинет».
    db.bootstrap_owner(config.id).await.unwrap();
    app_on_db(db, db_path, config, registration_open, api)
}

/// Приложение на уже подготовленной базе: нужно тестам прямой пересборки,
/// где миграции и bootstrap должны пройти до открытия роутера.
pub fn app_on_db(
    db: Db,
    db_path: PathBuf,
    config: Config,
    registration_open: bool,
    api: url::Url,
) -> TestApp {
    let bot = Bot::new(TOKEN).set_api_url(api);
    let config = Arc::new(config);
    let state = AppState {
        configs: Arc::new(Configs::new(config.clone())),
        config,
        db,
        bot,
        registration_open,
    };
    let router = super::router(state.clone());
    TestApp { state, router, db_path }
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
    multipart_with_token(question, None, filename, mime, bytes)
}

/// То же тело с меткой строки назначения — так грузит файл новый webapp.
pub fn multipart_body_with_identity(
    question: &str,
    token: &str,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    multipart_with_token(question, Some(token), filename, mime, bytes)
}

fn multipart_with_token(
    question: &str,
    token: Option<&str>,
    filename: &str,
    mime: &str,
    bytes: &[u8],
) -> (String, Vec<u8>) {
    let boundary = "----bot-test-boundary";
    let mut body = Vec::new();
    let mut fields = vec![("question", question)];
    if let Some(token) = token {
        fields.push(("token", token));
    }
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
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
    db.accept_parent_invite(&token, user_id, now)
        .await
        .unwrap()
        .unwrap()
        .value
}

/// Второй активный кабинет для проверок изоляции маршрутов: пользователь 2 и
/// его строка `tutors`. После вызова запись через общий `state.db` неоднозначна
/// (два активных кабинета): строки создавайте через `.scoped(TUTOR_ID)` /
/// `.scoped(OTHER_TUTOR_ID)`.
pub const OTHER_TUTOR_ID: i64 = 2;

pub async fn second_tutor(app: &TestApp) -> i64 {
    app.state
        .db
        .exec_test_sql(
            "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Борис');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Кабинет Бориса', 'active',
                     '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
        )
        .await
        .unwrap();
    OTHER_TUTOR_ID
}

/// Два активных кабинета с рабочими настройками: у обоих непустые списки окон,
/// иначе `Configs::get` читает пустую колонку как ошибку и `jobs::scopes`
/// пропускает кабинет. `tutors.id` ссылается на `users.id`, поэтому второй
/// кабинет вставляется вместе со своей строкой `users`.
pub async fn two_tutors(db: &Db, first: i64, second: i64) -> i64 {
    db.bootstrap_owner(first).await.unwrap();
    db.exec_test_sql(&format!(
        "INSERT INTO users (id, username, name) VALUES ({second}, NULL, 'Второй кабинет');
         INSERT INTO tutors (id, name, status, created_at, activated_at)
         VALUES ({second}, 'Второй кабинет', 'active',
                 '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')"
    ))
    .await
    .unwrap();
    let seed = BehaviorSettings {
        reminders: vec![5, 30, 1440],
        payment_reminders: vec![1, 3],
        homework_reminders: vec![3, 24],
        ..BehaviorSettings::test_default()
    };
    for tutor in [first, second] {
        db.scoped(tutor)
            .ensure_app_settings(&seed.to_row())
            .await
            .unwrap();
    }
    second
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

/// Запись урока в явном кабинете: после второго репетитора общий `state.db`
/// неоднозначен, а конфиг и база урока должны быть одного кабинета.
pub async fn book_for(app: &TestApp, tutor: i64, who: Who, start: NaiveDateTime) -> i64 {
    let db = app.state.db.scoped(tutor);
    let config = app.state.configs.get(&db).await.unwrap();
    service::booking::commit(&app.state.bot, &config, &db, who, start, 1, false)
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
                "has_main_web_app": false,
            }}))
            .into_response()
        } else if path.ends_with("/getfile") {
            let file_id = serde_json::from_slice::<Value>(&body)
                .ok()
                .and_then(|v| v["file_id"].as_str().map(str::to_string));
            match file_id {
                Some(file_id) if file_id == "hosted-too-big" => axum::Json(json!({
                    "ok": false,
                    "error_code": 400,
                    "description": "Bad Request: file is too big",
                }))
                .into_response(),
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
                        "parse_mode" => {
                            entry.insert(
                                "parse_mode".to_string(),
                                json!(field.text().await.unwrap()),
                            );
                        }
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

/// Тестовая RSA-пара, не секрет, только для заглушек FCM/OAuth.
pub const TEST_RSA_PRIVATE_KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvwIBADANBgkqhkiG9w0BAQEFAASCBKkwggSlAgEAAoIBAQC7g9lhkyT2HjTN\nuxqbXPizlFrYpfCerShBQOiViQBtcJte4SLo0AG8uxDMqU5qtrTmOSsoDdLUDqbq\n6MPpHINdeivaKH/zi+Zhd/bGfiD4PfpJgeXnDw2uXNCRjl701IVFJJqXHV4EciQs\nXzgdU69roZqJAoAROiYuft7IgIuIv0xYhKPw9m0E6jSNMKaJyeDBZL6aus6gaHOA\nnlwq5C9AUvYxMEh4mO2Oz48MlefBQoi2KmuGvOufAZO0syuh3Zvp+mdkNHLu6XJ7\nLNSPn3rd6F+BTHctExXRA9OT7RLxuFzJ8yGIxhI72gyK7lxYHOQ6hcdljHYPLbYj\nqfifANyhAgMBAAECggEACgUbopkoSnaGv8+VtmObbo0o5ZbIatI56nK7evIdMbvo\nsYM6SFKFJT6hwS3y4MTumbbIVZWXhHlb9gWGInjBlEco/LlZTPxWzTKJ30VyIZG+\nRBtK27P0OTMAeiavcEnC7VTtZdHN6lLnF+/mobqNDyVNirC1gzYmQCnLYc9spVvr\n5XgnuuyVl+R747msZf3FQIx1yg6r3EOQYIZZroTpR9X2UCV5tKE4hpGT+mx1T9Co\nEmxogP5u0YrMMV8+uNlQ7i3zrmGUbakauiYTObM9Vkw8NIGCtMgX08eht/TsIVNh\nTD/uAiSk1LvP43GJ4pLG5XI1eNgvWds6lCThz0u+AQKBgQD79Ijf7UFzdyOYk01V\n5zwlOjlbookMt9pg90mgH1zwUk4pLmXNvRaQANpBeGbzviU0jcclqcsU/fvnWgoE\n/UIyd7P8klIm0lhJwk0PMFUscB0VJIQ3sJD7xvFKv0Fw1pvwO73l0FD0k8eRnTrr\nOjwv1a6OLTnJsU7H9InYOFTDEQKBgQC+hnvAR9BsSaPUP6iIXM2IMA3UPQWcRB6e\nl3WdbNsIx8TmS8LjQmLY9ux9reIR9rCQBY57H9Y4SzrDln+fZi0Lnxg6QaLuvnJt\no1LgunyGKm0ZegsetzkaMeECNWjP/siayE6B5GqqDl3gAjYMquoZshnTGAmO1LDY\nTLKf4FhgkQKBgQCIOpjDUrof31wcxBB9kRCBJHEc7c3iVYo7AZoKfMq4mhfuxkp/\nKm0HoZ5g5ePsiHP/bWUvJRZMHGPWnGVsey8OsJBd0ROgL/1SrD8UJlL3OwtOgjcH\nEW3i5JdUjgKpKzCXfQXZO4B6LWkrf3L6+rrONmAyOZvURQ1OqhbaFOMnsQKBgQCz\nzcUSNHPtDh4vm5gYgMRzRy514tTdoafn8XZNCEM56RXYZR1aTfdtXLLY9PXKEC6W\n7LeHWQdY/x5JIUn2C35tXkqGCBWVDGR/NchsT3JfR8DIb1X5Od8I6pO3+uGckY2O\nDYWRrhg/vuk3E78ge1gMwfj/L8stYWo350IYAahGEQKBgQCSpPwwoRkOICBS2Tkt\nHzkwsr6tzU4DczPnpKTQl00t0dtyMCQOGKsYUBeqZfguLzgM7qPXbSJSk4V6NJYQ\nFTr/g71T77D8Vq1PDZdcQUaE1DM1VnpM30o7+Fpwiq6aH/xceVteS7FtcPKNzbZr\ndC+JF8qrgMJDX0tK/prIQcawdA==\n-----END PRIVATE KEY-----\n";

/// Тестовая RSA-пара, не секрет, только для заглушек FCM/OAuth.
pub const TEST_RSA_PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\nMIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAu4PZYZMk9h40zbsam1z4\ns5Ra2KXwnq0oQUDolYkAbXCbXuEi6NABvLsQzKlOara05jkrKA3S1A6m6ujD6RyD\nXXor2ih/84vmYXf2xn4g+D36SYHl5w8NrlzQkY5e9NSFRSSalx1eBHIkLF84HVOv\na6GaiQKAETomLn7eyICLiL9MWISj8PZtBOo0jTCmicngwWS+mrrOoGhzgJ5cKuQv\nQFL2MTBIeJjtjs+PDJXnwUKItiprhrzrnwGTtLMrod2b6fpnZDRy7ulyeyzUj596\n3ehfgUx3LRMV0QPTk+0S8bhcyfMhiMYSO9oMiu5cWBzkOoXHZYx2Dy22I6n4nwDc\noQIDAQAB\n-----END PUBLIC KEY-----\n";

/// JSON сервисного аккаунта для заглушки FCM: тестовый ключ, не секрет.
pub fn service_account_json() -> String {
    json!({
        "project_id": "test-project",
        "client_email": "stub@test-project.iam.gserviceaccount.com",
        "private_key": TEST_RSA_PRIVATE_KEY,
    })
    .to_string()
}

/// Поддельные OAuth2 и FCM HTTP v1 на одном локальном сервере (образец —
/// telegram_stub выше). Выдача токена проверяет RS256-подпись JWT переданным
/// открытым ключом и пишет claims в журнал; приём сообщений пишет тело,
/// заголовок Authorization, статус и путь. Маркеры токенов устройств:
/// stub-unregistered → 404 UNREGISTERED, stub-invalid → 400 INVALID_ARGUMENT,
/// stub-error → 500 INTERNAL, остальные → 200. Неверный Bearer → 401.
pub async fn fcm_stub(log: Arc<Mutex<Vec<Value>>>, public_key_pem: &str) -> url::Url {
    let key = DecodingKey::from_rsa_pem(public_key_pem.as_bytes()).unwrap();
    let app = Router::new().fallback(move |request: axum::extract::Request| {
        let log = log.clone();
        let key = key.clone();
        async move {
            let path = request.uri().path().to_string();
            let headers = request.headers().clone();
            let bytes = axum::body::to_bytes(request.into_body(), usize::MAX).await.unwrap();
            if path == "/token" {
                let form: std::collections::HashMap<String, String> =
                    url::form_urlencoded::parse(&bytes).into_owned().collect();
                let mut validation = Validation::new(Algorithm::RS256);
                validation.validate_aud = false; // aud проверяет тест по журналу
                let assertion = form.get("assertion").cloned().unwrap_or_default();
                match jsonwebtoken::decode::<Value>(&assertion, &key, &validation) {
                    Ok(data)
                        if form.get("grant_type").map(String::as_str)
                            == Some("urn:ietf:params:oauth:grant-type:jwt-bearer") =>
                    {
                        log.lock().unwrap().push(json!({"token_claims": data.claims}));
                        axum::Json(json!({"access_token": "stub-access-token",
                            "token_type": "Bearer", "expires_in": 3600}))
                        .into_response()
                    }
                    _ => (
                        StatusCode::BAD_REQUEST,
                        axum::Json(json!({"error": "invalid_grant"})),
                    )
                        .into_response(),
                }
            } else if path.starts_with("/v1/projects/") && path.ends_with("/messages:send") {
                let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
                let authorization = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_string();
                let token = body["message"]["token"].as_str().unwrap_or("");
                let (status, response) = if authorization != "Bearer stub-access-token" {
                    (
                        StatusCode::UNAUTHORIZED,
                        json!({"error": {"code": 401, "status": "UNAUTHENTICATED"}}),
                    )
                } else {
                    match token {
                        "stub-unregistered" => (
                            StatusCode::NOT_FOUND,
                            json!({"error": {"code": 404, "message": "Requested entity was not found.", "status": "UNREGISTERED"}}),
                        ),
                        "stub-invalid" => (
                            StatusCode::BAD_REQUEST,
                            json!({"error": {"code": 400, "message": "Invalid value at 'message.token'.", "status": "INVALID_ARGUMENT"}}),
                        ),
                        "stub-error" => (
                            StatusCode::INTERNAL_SERVER_ERROR,
                            json!({"error": {"code": 500, "status": "INTERNAL"}}),
                        ),
                        _ => (
                            StatusCode::OK,
                            json!({"name": "projects/test-project/messages/stub"}),
                        ),
                    }
                };
                log.lock().unwrap().push(json!({"send": body, "authorization": authorization,
                    "status": status.as_u16(), "path": path}));
                (status, axum::Json(response)).into_response()
            } else {
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(json!({"error": {"code": 404, "status": "NOT_FOUND"}})),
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
