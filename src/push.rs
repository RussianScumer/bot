//! Push-уведомления в Android-приложение через FCM HTTP v1.
//! Ошибки только логируются: push не влияет на доставку Telegram и не останавливает бота.
use crate::db::Db;
use anyhow::{Context, Result, bail};
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const OAUTH_URL: &str = "https://oauth2.googleapis.com/token";
const FCM_BASE: &str = "https://fcm.googleapis.com";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const TITLE: &str = "Приложение";

static PUSH: OnceLock<Push> = OnceLock::new();

/// Включает push по файлу сервисного аккаунта; любая ошибка — только лог, бот работает дальше.
pub fn init(path: Option<&Path>, db: Db) {
    let Some(path) = path else {
        log::info!("FCM_SERVICE_ACCOUNT не задан, push-уведомления выключены");
        return;
    };
    match load(path, db) {
        Ok(push) => {
            log::info!("Push-уведомления включены (проект {})", push.client.project_id);
            let _ = PUSH.set(push);
        }
        // Содержимое файла и private_key в лог не попадают: только путь и текст ошибки.
        Err(err) => log::warn!("Push-уведомления выключены: {err}"),
    }
}

fn load(path: &Path, db: Db) -> Result<Push> {
    let json = std::fs::read_to_string(path)
        .with_context(|| format!("не удалось прочитать {}", path.display()))?;
    let client = FcmClient::from_json(&json, OAUTH_URL, FCM_BASE)?;
    Ok(Push { client, db })
}

/// Рассылка push всем устройствам пользователя; fire-and-forget, без runtime — no-op.
/// Вызывается из notify до проверки отрицательного id: web-ученикам push тоже нужен.
pub fn fanout(user_id: i64, text: &str, route: &str) {
    let Some(push) = PUSH.get() else { return };
    let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
    let push = push.clone();
    let text = text.to_string();
    let route = route.to_string();
    handle.spawn(async move { push.send_to_user(user_id, &text, &route).await });
}

/// Тестовый вход: Task 2 инициализирует ручку заглушкой ровно в одном тесте.
#[cfg(test)]
#[allow(dead_code)] // используется тестами notify (задача 2), здесь только объявлен
pub(crate) fn init_for_tests(json: &str, oauth_url: &str, fcm_base: &str, db: Db) {
    let client = FcmClient::from_json(json, oauth_url, fcm_base).unwrap();
    let _ = PUSH.set(Push { client, db });
}

#[derive(Clone)]
struct Push {
    client: FcmClient,
    db: Db,
}

impl Push {
    async fn send_to_user(&self, user_id: i64, text: &str, route: &str) {
        // Обрезка по символам (не байтам): текст русский.
        let body: String = text.chars().take(1000).collect();
        let route = if route.is_empty() { "/" } else { route };
        let tokens = match self.db.devices_of_user(user_id).await {
            Ok(tokens) => tokens,
            Err(err) => {
                log::warn!("Push: не удалось получить устройства пользователя {user_id}: {err}");
                return;
            }
        };
        for token in tokens {
            match self.client.send(&token, TITLE, &body, route).await {
                Ok(SendOutcome::Sent) => {}
                Ok(SendOutcome::InvalidToken) => {
                    if let Err(err) = self.db.delete_device(&token, user_id).await {
                        log::warn!("Push: не удалось удалить недействительное устройство пользователя {user_id}: {err}");
                    } else {
                        log::info!("Push: удалено недействительное устройство пользователя {user_id}");
                    }
                }
                Err(err) => log::warn!("Push пользователю {user_id} не отправлен: {err}"),
            }
        }
    }
}

struct CachedToken {
    access_token: String,
    expires_at: Instant,
}

enum SendOutcome {
    Sent,
    InvalidToken,
}

#[derive(Clone)]
struct FcmClient {
    http: reqwest::Client,
    project_id: String,
    client_email: String,
    key: EncodingKey,
    oauth_url: String,
    fcm_base: String,
    cache: Arc<tokio::sync::Mutex<Option<CachedToken>>>,
}

impl FcmClient {
    fn from_json(json: &str, oauth_url: &str, fcm_base: &str) -> Result<FcmClient> {
        #[derive(serde::Deserialize)]
        struct ServiceAccount {
            project_id: String,
            client_email: String,
            private_key: String,
        }
        let sa: ServiceAccount = serde_json::from_str(json)
            .context("не удалось разобрать JSON сервисного аккаунта")?;
        let key = EncodingKey::from_rsa_pem(sa.private_key.as_bytes())
            .context("не удалось разобрать private_key сервисного аккаунта")?;
        let http = reqwest::Client::builder().timeout(Duration::from_secs(30)).build()?;
        Ok(FcmClient {
            http,
            project_id: sa.project_id,
            client_email: sa.client_email,
            key,
            oauth_url: oauth_url.to_string(),
            fcm_base: fcm_base.trim_end_matches('/').to_string(),
            cache: Arc::new(tokio::sync::Mutex::new(None)),
        })
    }

    /// OAuth2-токен сервисного аккаунта; кэш до 60 секунд до истечения.
    async fn access_token(&self) -> Result<String> {
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.as_ref() {
            if Instant::now() < cached.expires_at {
                return Ok(cached.access_token.clone());
            }
        }
        let iat = chrono::Utc::now().timestamp();
        let claims = serde_json::json!({
            "iss": self.client_email, "scope": SCOPE, "aud": self.oauth_url,
            "iat": iat, "exp": iat + 3600,
        });
        let assertion = jsonwebtoken::encode(&Header::new(Algorithm::RS256), &claims, &self.key)?;
        let response = self.http.post(&self.oauth_url)
            .form(&[("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                    ("assertion", assertion.as_str())])
            .send().await.context("не удалось получить OAuth2-токен FCM")?
            .error_for_status().context("OAuth2-токен FCM не выдан")?;
        #[derive(serde::Deserialize)]
        struct TokenResponse {
            access_token: String,
            expires_in: u64,
        }
        let token: TokenResponse = response.json().await.context("не удалось разобрать ответ OAuth2")?;
        let expires_at = Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(60));
        *cache = Some(CachedToken { access_token: token.access_token.clone(), expires_at });
        Ok(token.access_token)
    }

    async fn send(&self, token: &str, title: &str, body: &str, route: &str) -> Result<SendOutcome> {
        let access = self.access_token().await?;
        let url = format!("{}/v1/projects/{}/messages:send", self.fcm_base, self.project_id);
        let payload = serde_json::json!({
            "message": {
                "token": token,
                "data": {"title": title, "body": body, "route": route},
                "android": {"priority": "high"},
            }
        });
        let response = self.http.post(&url).bearer_auth(access).json(&payload)
            .send().await.context("не удалось отправить push в FCM")?;
        let status = response.status();
        if status.is_success() {
            return Ok(SendOutcome::Sent);
        }
        let text = response.text().await.unwrap_or_default();
        let error_status = serde_json::from_str::<serde_json::Value>(&text).ok()
            .and_then(|v| v["error"]["status"].as_str().map(str::to_string));
        if (status == reqwest::StatusCode::NOT_FOUND && error_status.as_deref() == Some("UNREGISTERED"))
            || (status == reqwest::StatusCode::BAD_REQUEST && error_status.as_deref() == Some("INVALID_ARGUMENT"))
        {
            return Ok(SendOutcome::InvalidToken);
        }
        bail!("FCM вернул {status}: {text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::User;
    use crate::web::testing;
    use chrono::SubsecRound;
    use serde_json::{Value, json};
    use std::sync::Mutex;

    async fn stub_client(log: Arc<Mutex<Vec<Value>>>) -> (FcmClient, url::Url) {
        let base = testing::fcm_stub(log, testing::TEST_RSA_PUBLIC_KEY).await;
        let client = FcmClient::from_json(
            &testing::service_account_json(),
            &format!("{base}token"),
            base.as_str(),
        )
        .unwrap();
        (client, base)
    }

    /// Web-ученик с отрицательным id и его устройства: строка users обязательна (FK).
    async fn web_user(db: &Db, tokens: &[&str]) {
        db.upsert_user(&User { id: -5, username: None, name: "Веб".into() })
            .await
            .unwrap();
        for token in tokens {
            db.upsert_device(token, -5, chrono::Utc::now().trunc_subsecs(0))
                .await
                .unwrap();
        }
    }

    /// Записи журнала о отправке (без записей выдачи OAuth-токена).
    fn sends(log: &[Value]) -> Vec<&Value> {
        log.iter().filter(|v| v.get("send").is_some()).collect()
    }

    #[tokio::test]
    async fn jwt_claims_and_token_cache() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (client, base) = stub_client(log.clone()).await;
        client.send("tok-a", TITLE, "текст", "/").await.unwrap();
        client.send("tok-b", TITLE, "текст", "/").await.unwrap();
        let log = log.lock().unwrap();
        // Две отправки — одна выдача токена: кэш работает.
        let claims: Vec<&Value> = log.iter().filter_map(|v| v.get("token_claims")).collect();
        assert_eq!(claims.len(), 1);
        let claims = claims[0];
        assert_eq!(claims["iss"], json!("stub@test-project.iam.gserviceaccount.com"));
        assert_eq!(claims["scope"], json!(SCOPE));
        assert_eq!(claims["aud"], json!(format!("{base}token")));
        assert_eq!(claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(), 3600);
        let entries = sends(&log);
        assert_eq!(entries.len(), 2);
        for entry in entries {
            assert_eq!(entry["authorization"], json!("Bearer stub-access-token"));
            assert_eq!(entry["status"], json!(200));
            assert_eq!(entry["path"], json!("/v1/projects/test-project/messages:send"));
        }
    }

    #[tokio::test]
    async fn send_payload_is_data_only() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let (client, _base) = stub_client(log.clone()).await;
        client.send("device-token", "Приложение", "текст", "/lesson/123").await.unwrap();
        let log = log.lock().unwrap();
        let entry = sends(&log)[0];
        assert_eq!(
            entry["send"],
            json!({
                "message": {
                    "token": "device-token",
                    "data": {"title": "Приложение", "body": "текст", "route": "/lesson/123"},
                    "android": {"priority": "high"},
                }
            })
        );
        assert!(entry["send"]["message"].get("notification").is_none());
    }

    #[tokio::test]
    async fn invalid_tokens_are_deleted() {
        let app = testing::app("push-invalid").await;
        let db = &app.state.db;
        web_user(db, &["good-token", "stub-unregistered", "stub-invalid"]).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let (client, _base) = stub_client(log.clone()).await;
        let push = Push { client, db: db.clone() };
        push.send_to_user(-5, "текст", "/").await;
        assert_eq!(db.devices_of_user(-5).await.unwrap(), ["good-token"]);
        let log = log.lock().unwrap();
        let statuses: Vec<i64> = sends(&log)
            .iter()
            .map(|v| v["status"].as_i64().unwrap())
            .collect();
        // Порядок устройств — ORDER BY token: good-token, stub-invalid, stub-unregistered.
        assert_eq!(statuses, [200, 400, 404]);
    }

    #[tokio::test]
    async fn errors_keep_devices() {
        let app = testing::app("push-errors").await;
        let db = &app.state.db;
        web_user(db, &["stub-error"]).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let (client, _base) = stub_client(log.clone()).await;
        let push = Push { client, db: db.clone() };
        push.send_to_user(-5, "текст", "/").await;
        assert_eq!(db.devices_of_user(-5).await.unwrap(), ["stub-error"]);
        let statuses: Vec<i64> = sends(&log.lock().unwrap())
            .iter()
            .map(|v| v["status"].as_i64().unwrap())
            .collect();
        assert_eq!(statuses, [500]);

        // OAuth недоступен (закрытый порт): отправка падает, устройство остаётся, без паники.
        let client = FcmClient::from_json(
            &testing::service_account_json(),
            "http://127.0.0.1:9/token",
            "http://127.0.0.1:9",
        )
        .unwrap();
        let push = Push { client, db: db.clone() };
        push.send_to_user(-5, "текст", "/").await;
        assert_eq!(db.devices_of_user(-5).await.unwrap(), ["stub-error"]);
    }

    #[tokio::test]
    async fn truncation_and_default_route() {
        let app = testing::app("push-trunc").await;
        let db = &app.state.db;
        web_user(db, &["device-token"]).await;
        let log = Arc::new(Mutex::new(Vec::new()));
        let (client, _base) = stub_client(log.clone()).await;
        let push = Push { client, db: db.clone() };
        push.send_to_user(-5, &"я".repeat(1500), "").await;
        let log = log.lock().unwrap();
        let entry = sends(&log)[0];
        assert_eq!(entry["send"]["message"]["data"]["body"], json!("я".repeat(1000)));
        assert_eq!(entry["send"]["message"]["data"]["route"], json!("/"));
    }

    #[test]
    fn fanout_without_init_is_noop() {
        // Без runtime и без инициализации: просто возвращается, не паникует.
        super::fanout(-1, "текст", "/");
    }

    #[test]
    fn load_and_init_tolerate_errors() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let app = rt.block_on(testing::app("push-load"));
        let db = app.state.db.clone();
        assert!(load(Path::new("/nonexistent/fcm.json"), db.clone()).is_err());
        let bad_path =
            std::env::temp_dir().join(format!("bot-test-push-{}.json", std::process::id()));
        std::fs::write(&bad_path, "not json").unwrap();
        assert!(load(&bad_path, db.clone()).is_err());
        // init с битым файлом и без файла — только лог, без паники и без установки ручки.
        init(Some(&bad_path), db.clone());
        init(None, db.clone());
        // Валидный JSON разбирается; init с ним НЕ вызываем: ручка процесса получила бы боевые адреса.
        std::fs::write(&bad_path, testing::service_account_json()).unwrap();
        assert!(load(&bad_path, db.clone()).is_ok());
        let _ = std::fs::remove_file(&bad_path);
    }
}