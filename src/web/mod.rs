//! Веб-приложение: JSON API под /api и статика сборки webapp на остальных путях.
pub mod auth;
pub mod dto;
pub mod error;
pub mod extract;
pub mod routes;
#[cfg(test)]
pub mod testing;

use crate::{config::Config, db::Db};
use axum::Router;
use std::sync::Arc;
use teloxide::Bot;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: Db,
    pub bot: Bot,
}

pub fn router(state: AppState) -> Router {
    let dir = &state.config.webapp_dir;
    // Пути приложения (#/week и т. п.) и любые неизвестные файлы отдают index.html.
    let app = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
    Router::new()
        .nest("/api", routes::api())
        .fallback_service(app)
        .with_state(state)
}

pub async fn serve(state: AppState) {
    let addr = state.config.http_addr;
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(listener) => listener,
        Err(err) => {
            log::error!("Веб-приложение не запущено: не удалось занять {addr}: {err}");
            return;
        }
    };
    log::info!("Веб-приложение слушает {addr}");
    if let Err(err) = axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    {
        log::error!("Веб-сервер остановился: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{Body, Bytes},
        http::{HeaderMap, Request, StatusCode},
    };
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use tower::ServiceExt;

    const INDEX: &str = "<!doctype html><title>app</title>";

    async fn app(name: &str) -> (Router, PathBuf, PathBuf) {
        let pid = std::process::id();
        let db_path = std::env::temp_dir().join(format!("bot-test-web-{name}-{pid}.db"));
        let _ = std::fs::remove_file(&db_path);
        let db = Db::connect(&format!("sqlite://{}", db_path.display()))
            .await
            .unwrap();
        let dir = std::env::temp_dir().join(format!("bot-test-web-{name}-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets")).unwrap();
        std::fs::write(dir.join("index.html"), INDEX).unwrap();
        std::fs::write(dir.join("assets/app.js"), "console.log(1)").unwrap();
        let config = Config {
            id: 1,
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
            webapp_dir: dir.clone(),
            uploads_dir: dir.join("uploads"),
        };
        let bot = Bot::new("0:test").set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let state = AppState {
            config: Arc::new(config),
            db,
            bot,
        };
        (router(state), db_path, dir)
    }

    async fn get(app: &Router, uri: &str) -> (StatusCode, HeaderMap, Bytes) {
        let request = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, bytes)
    }

    #[tokio::test]
    async fn unknown_api_path_is_json_404() {
        let (app, db_path, dir) = app("api404").await;
        for uri in ["/api/nope", "/api"] {
            let (status, headers, body) = get(&app, uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            let content_type = headers["content-type"].to_str().unwrap();
            assert!(content_type.starts_with("application/json"), "{uri}");
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body, json!({ "error": "Не найдено" }), "{uri}");
        }
        let _ = std::fs::remove_file(db_path);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn spa_serves_files_and_falls_back_to_index() {
        let (app, db_path, dir) = app("spa").await;
        let (status, _, body) = get(&app, "/assets/app.js").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "console.log(1)");
        for uri in ["/", "/week/2026-11-02"] {
            let (status, _, body) = get(&app, uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(body, INDEX, "{uri}");
        }
        let _ = std::fs::remove_file(db_path);
        let _ = std::fs::remove_dir_all(dir);
    }
}
