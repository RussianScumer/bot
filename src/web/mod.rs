//! Веб-приложение: JSON API под /api и статика сборки webapp на остальных путях.
pub mod auth;
pub mod dto;
pub mod error;
pub mod extract;
pub mod routes;
#[cfg(test)]
pub mod testing;

use crate::{
    config::{Config, Configs},
    db::Db,
};
use axum::{Router, http::{HeaderValue, Method, header}};
use std::sync::Arc;
use teloxide::Bot;
use tower_http::cors::CorsLayer;
use tower_http::services::{ServeDir, ServeFile};

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    /// Тот же кэш, что у бота: сохранение настроек обновляет и его.
    pub configs: Arc<Configs>,
    pub db: Db,
    pub bot: Bot,
    /// Открыта ли самостоятельная регистрация кабинета: одно значение
    /// `PUBLIC_REGISTRATION`, прочитанное на старте, по умолчанию закрыто.
    /// Тесты открывают флаг через `web::testing::app_with_registration`.
    /// Потребители — `/api/me` и `POST /api/workspaces`.
    pub registration_open: bool,
}

pub fn router(state: AppState) -> Router {
    let dir = &state.config.webapp_dir;
    // Пути приложения (#/week и т. п.) и любые неизвестные файлы отдают index.html.
    let app = ServeDir::new(dir).fallback(ServeFile::new(dir.join("index.html")));
    // CORS только для /api: WebView приложения (tauri.localhost) ходит с Bearer-токеном,
    // cookie cross-origin не используются (allow_credentials не включаем).
    let cors = CorsLayer::new()
        .allow_origin([
            HeaderValue::from_static("https://tauri.localhost"),
            HeaderValue::from_static("http://tauri.localhost"),
        ])
        .allow_methods([Method::GET, Method::POST, Method::PUT, Method::DELETE, Method::OPTIONS])
        .allow_headers([header::AUTHORIZATION, header::CONTENT_TYPE])
        .max_age(std::time::Duration::from_secs(86400));
    Router::new()
        .nest(
            "/api",
            routes::api(state.config.lesson_file_max()).layer(cors),
        )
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
    use crate::config::BehaviorSettings;
    use axum::{
        body::{Body, Bytes},
        http::{HeaderMap, Request, StatusCode},
    };
    use serde_json::{Value, json};
    use std::path::PathBuf;
    use std::sync::RwLock;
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
            behavior: RwLock::new(BehaviorSettings::test_default()),
            id: 1,
            database_url: String::new(),
            webapp_url: Some(url::Url::parse("https://app.example.ru").unwrap()),
            site_url: Some(url::Url::parse("https://site.example.ru").unwrap()),
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: dir.clone(),
            uploads_dir: dir.join("uploads"),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        };
        let bot = Bot::new("0:test").set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap());
        let config = Arc::new(config);
        let state = AppState {
            configs: Arc::new(Configs::new(config.clone())),
            config,
            db,
            bot,
            registration_open: false,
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

    #[tokio::test]
    async fn cors_preflight() {
        let (app, db_path, dir) = app("cors-preflight").await;
        for origin in ["https://tauri.localhost", "http://tauri.localhost"] {
            let request = Request::builder()
                .method(Method::OPTIONS)
                .uri("/api/me")
                .header("origin", origin)
                .header("access-control-request-method", "GET")
                .header("access-control-request-headers", "authorization")
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            assert_eq!(parts.status, StatusCode::OK, "{origin}");
            assert!(bytes.is_empty(), "{origin}");
            let headers = &parts.headers;
            assert_eq!(
                headers["access-control-allow-origin"].to_str().unwrap(),
                origin
            );
            let methods = headers["access-control-allow-methods"].to_str().unwrap();
            for m in ["GET", "POST", "PUT", "DELETE", "OPTIONS"] {
                assert!(methods.contains(m), "{methods}");
            }
            let allow_headers =
                headers["access-control-allow-headers"].to_str().unwrap().to_lowercase();
            assert!(allow_headers.contains("authorization"), "{allow_headers}");
            assert!(allow_headers.contains("content-type"), "{allow_headers}");
            assert_eq!(headers["access-control-max-age"].to_str().unwrap(), "86400");
            assert!(headers.get("access-control-allow-credentials").is_none());
        }
        let _ = std::fs::remove_file(db_path);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn cors_actual_and_other_origins() {
        let (app, db_path, dir) = app("cors-origins").await;
        async fn get_with_origin(
            app: &Router,
            uri: &str,
            origin: &str,
        ) -> (StatusCode, HeaderMap, Bytes) {
            let request = Request::builder()
                .uri(uri)
                .header("origin", origin)
                .body(Body::empty())
                .unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            (parts.status, parts.headers, bytes)
        }

        let (status, headers, _) =
            get_with_origin(&app, "/api/auth/info", "https://tauri.localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            headers["access-control-allow-origin"].to_str().unwrap(),
            "https://tauri.localhost"
        );

        let (status, headers, _) =
            get_with_origin(&app, "/api/auth/info", "https://evil.example").await;
        assert_eq!(status, StatusCode::OK);
        assert!(headers.get("access-control-allow-origin").is_none());

        // Статика вне /api: CORS-заголовков нет.
        let (status, headers, body) =
            get_with_origin(&app, "/assets/app.js", "https://tauri.localhost").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, "console.log(1)");
        assert!(headers.get("access-control-allow-origin").is_none());

        let _ = std::fs::remove_file(db_path);
        let _ = std::fs::remove_dir_all(dir);
    }
}
