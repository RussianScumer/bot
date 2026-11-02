//! Общая обвязка тестов API: состояние на временной базе, подпись initData, вызов роутера.
use super::{AppState, auth};
use crate::{
    config::Config,
    db::Db,
    models::{Student, User, Who},
    service,
};
use axum::{
    Router,
    body::Body,
    http::{Method, Request, StatusCode},
};
use chrono::NaiveDateTime;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};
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
        day_start: chrono::NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
        day_end: chrono::NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
        step_minutes: 60,
        lesson_minutes: 60,
        database_url: String::new(),
        webapp_url: Some(url::Url::parse("https://app.example.ru").unwrap()),
        http_addr: "0.0.0.0:8080".parse().unwrap(),
        webapp_dir: std::env::temp_dir().join("bot-test-web-nodir"),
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
    let mut request = Request::builder().method(method).uri(uri);
    if let Some(id) = user_id {
        request = request.header("authorization", format!("tma {}", init_data(id)));
    }
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (parts.status, value)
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

/// Поддельный Bot API на 127.0.0.1: отвечает только на getMe, всё остальное — ошибка.
pub async fn telegram_stub() -> url::Url {
    async fn handler(uri: axum::http::Uri) -> axum::Json<Value> {
        if uri.path().to_ascii_lowercase().ends_with("/getme") {
            axum::Json(json!({"ok": true, "result": {
                "id": 999,
                "is_bot": true,
                "first_name": "Бот",
                "username": BOT_USERNAME,
                "can_join_groups": false,
                "can_read_all_group_messages": false,
                "supports_inline_queries": false,
            }}))
        } else {
            axum::Json(json!({"ok": false, "error_code": 400, "description": "Bad Request: stub"}))
        }
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new().fallback(handler);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url::Url::parse(&format!("http://{addr}/")).unwrap()
}
