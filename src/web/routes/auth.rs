//! Браузерная сессия: вход через Telegram Login Widget, по ссылке бота, по паролю и выход.
use super::NOT_FOUND;
use crate::web::{AppState, auth, error::ApiError, extract::ApiJson};
use crate::{
    db::{
        ChangePasswordOutcome, PasswordLoginOutcome, TelegramLinkIssue, WebLoginRedeemError,
        WidgetLoginOutcome,
    },
    invite,
    login_throttle,
    models::User,
    service::{self, Refusal},
    web_account,
    web_login,
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use chrono::SubsecRound;
use teloxide::prelude::Requester;

/// Без проверки входа: выход доступен всегда, cookie стирается в любом случае;
/// сессия удаляется по Bearer или cookie.
pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> impl IntoResponse {
    let token = auth::bearer_session(&headers).or_else(|| auth::cookie_session(&headers));
    if let Some(token) = token {
        if let Err(err) = state.db.delete_session(&auth::session_hash(&token)).await {
            log::error!("Не удалось удалить сессию при выходе: {err:#}");
        }
    }
    (
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::clear_session_cookie())],
    )
}

/// Вход через Telegram Login Widget: подпись → кабинет → сессия в cookie.
pub async fn telegram(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<auth::WidgetBody>,
) -> Result<impl IntoResponse, ApiError> {
    let now = service::now_utc(&state.config);
    let proof = auth::validate_widget_proof(&body, state.bot.token(), now.timestamp())
        .map_err(ApiError::Unauthorized)?;
    let replay_expires_at = chrono::DateTime::<chrono::Utc>::from_timestamp(
        body.auth_date.saturating_add(auth::MAX_AGE_SECS),
        0,
    )
    .unwrap_or(now);
    let token = auth::new_session_token();
    let user = User {
        id: proof.user.id,
        username: body.username.clone(),
        name: proof.user.full_name(),
    };
    let outcome = state
        .db
        .create_widget_session(
            &user,
            &proof.proof_hash,
            &auth::session_hash(&token),
            now,
            now + chrono::TimeDelta::days(auth::SESSION_DAYS),
            replay_expires_at,
        )
        .await?;
    match outcome {
        WidgetLoginOutcome::Issued => Ok((
            StatusCode::NO_CONTENT,
            [(header::SET_COOKIE, auth::session_cookie(&token))],
        )),
        WidgetLoginOutcome::Replayed => Err(ApiError::Unauthorized(auth::BAD_AUTH)),
        WidgetLoginOutcome::NotServed => Err(ApiError::Forbidden(auth::STRANGER)),
    }
}

/// Тело `POST /api/auth/link`: токен из ссылки `/start weblogin`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct LinkBody {
    token: String,
}

/// Вход по одноразовой ссылке от бота: токен → сессия в cookie.
pub async fn link(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<LinkBody>,
) -> Result<impl IntoResponse, ApiError> {
    if state.config.site_url.is_none() {
        return Err(Refusal::NotFound(NOT_FOUND).into());
    }
    let now = service::now_utc(&state.config).trunc_subsecs(0);
    let token = auth::new_session_token();
    // Проверка срока, кабинета и членства, отметка used_at и вставка сессии —
    // одна транзакция: отказ не тратит ссылку и не оставляет cookie.
    let redeemed = state
        .db
        .redeem_web_login(
            &body.token,
            &auth::session_hash(&token),
            now,
            now + chrono::TimeDelta::days(auth::SESSION_DAYS),
        )
        .await?;
    match redeemed {
        Ok(()) => {}
        Err(WebLoginRedeemError::NotFound) => {
            return Err(Refusal::NotFound("Ссылка не найдена").into());
        }
        Err(WebLoginRedeemError::Used) => {
            return Err(Refusal::Locked("Ссылка уже использована").into());
        }
        Err(WebLoginRedeemError::Expired) => {
            return Err(Refusal::Locked("Срок действия ссылки истёк").into());
        }
        Err(WebLoginRedeemError::NotServed) => {
            return Err(ApiError::Forbidden(auth::STRANGER));
        }
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::session_cookie(&token))],
    ))
}

/// Единый отказ входа по паролю: не раскрывает, что именно неверно.
pub const BAD_CREDENTIALS: &str = "Неверный логин или пароль";

/// Единый отказ ограничения частоты: не раскрывает, какой ключ сработал.
pub const TOO_MANY: &str = "Слишком много попыток входа. Попробуйте позже";

/// Тело `POST /api/auth/password`: логин-телефон и пароль.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PasswordBody {
    login: String,
    password: String,
}

/// Вход по паролю для ученика без Telegram: телефон → хеш → роль → сессия в cookie.
pub async fn password(
    State(state): State<AppState>,
    auth::ClientIp(ip): auth::ClientIp,
    ApiJson(body): ApiJson<PasswordBody>,
) -> Result<impl IntoResponse, ApiError> {
    let now = service::now_utc(&state.config);
    let ip_key = format!("ip:{ip}");
    if let Some(retry_after) = state
        .db
        .try_reserve_attempt(&ip_key, login_throttle::MAX_IP_ATTEMPTS, now)
        .await?
    {
        return Err(ApiError::TooManyRequests {
            text: TOO_MANY.to_string(),
            retry_after,
        });
    }
    let Some(login) = web_account::normalize_phone(&body.login) else {
        return Err(ApiError::Unauthorized(BAD_CREDENTIALS));
    };
    let login_key = format!("login:{login}");
    if let Some(retry_after) = state
        .db
        .try_reserve_attempt(&login_key, login_throttle::MAX_LOGIN_FAILURES, now)
        .await?
    {
        return Err(ApiError::TooManyRequests {
            text: TOO_MANY.to_string(),
            retry_after,
        });
    }
    let Some((user_id, password_hash, credential_tutor)) =
        state.db.web_account_by_login(&login).await?
    else {
        return Err(ApiError::Unauthorized(BAD_CREDENTIALS));
    };
    if !web_account::verify_password(&body.password, &password_hash) {
        return Err(ApiError::Unauthorized(BAD_CREDENTIALS));
    }
    state.db.throttle_clear(&login_key).await?;
    // Пароль открывает только кабинет, который его выдал, и только пока
    // пользователь в нём состоит. Хеш и членство перечитываются в транзакции
    // выдачи: конкурентный сброс, деактивация или смена пароля не оставят
    // сессию от устаревшей проверки.
    let Some(tutor) = credential_tutor else {
        return Err(ApiError::Forbidden(auth::STRANGER));
    };
    let now = service::now_utc(&state.config).trunc_subsecs(0);
    let token = auth::new_session_token();
    let issued = state
        .db
        .scoped(tutor)
        .create_tutor_session_if_password_unchanged(
            user_id,
            &password_hash,
            &auth::session_hash(&token),
            now,
            now + chrono::TimeDelta::days(auth::SESSION_DAYS),
        )
        .await?;
    match issued {
        PasswordLoginOutcome::Issued => {}
        PasswordLoginOutcome::PasswordChanged => {
            return Err(ApiError::Unauthorized(BAD_CREDENTIALS));
        }
        PasswordLoginOutcome::NotServed => {
            return Err(ApiError::Forbidden(auth::STRANGER));
        }
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::session_cookie(&token))],
    ))
}

/// У вызывающего нет входа по паролю: только Telegram.
pub const NO_WEB_LOGIN: &str = "У вас нет входа по паролю";
/// Аккаунт уже привязан к Telegram: привязка доступна только синтетическим id.
pub const ALREADY_LINKED: &str = "Этот аккаунт уже привязан к Telegram";
/// Глобальное слияние с Telegram недоступно аккаунту, который состоит более
/// чем в одном кабинете: сессия одного кабинета не должна переносить членства
/// другого.
pub const SHARED_IDENTITY: &str =
    "Аккаунт есть в нескольких кабинетах: привязка к Telegram недоступна";
/// Текущий пароль не совпал с хешем (422, не 401: иначе webapp выкинет на экран входа).
pub const BAD_CURRENT: &str = "Текущий пароль неверен";
/// Новый пароль вне 8..=128 символов.
pub const BAD_NEW_PASSWORD: &str = "Новый пароль — от 8 до 128 символов";
/// Новый пароль совпадает с текущим.
pub const SAME_PASSWORD: &str = "Новый пароль должен отличаться от текущего";
/// Текущий пароль уже сменили, пока запрос проверял прежний (409).
pub const PASSWORD_CHANGED: &str = "Пароль уже изменён. Войдите заново";

/// Тело `POST /api/auth/password/change`: текущий и новый пароли.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct ChangePasswordBody {
    current: String,
    new: String,
}

/// Самостоятельная смена пароля: проверки, новый хеш и одна свежая сессия.
///
/// Порядок проверок — часть контракта: наличие входа, ограничение частоты по
/// `user:<id>`, длина и отличие нового пароля (не считаются неудачами), проверка
/// текущего (неудача считается). Все прочие сессии пользователя отзываются.
pub async fn change_password(
    caller: auth::Caller,
    tenant: auth::Tenant,
    ApiJson(body): ApiJson<ChangePasswordBody>,
) -> Result<impl IntoResponse, ApiError> {
    let now = service::now_utc(&tenant.config);
    let Some(hash) = tenant.db.web_password_hash(caller.user.id).await? else {
        return Err(Refusal::NotFound(NO_WEB_LOGIN).into());
    };
    let key = format!("user:{}", caller.user.id);
    if let Some(retry_after) = tenant
        .db
        .throttle_check(&key, login_throttle::MAX_LOGIN_FAILURES, now)
        .await?
    {
        return Err(ApiError::TooManyRequests {
            text: TOO_MANY.to_string(),
            retry_after,
        });
    }
    let len = body.new.chars().count();
    if !(8..=128).contains(&len) {
        return Err(Refusal::Invalid(BAD_NEW_PASSWORD.to_string()).into());
    }
    if body.new == body.current {
        return Err(Refusal::Invalid(SAME_PASSWORD.to_string()).into());
    }
    if let Some(retry_after) = tenant
        .db
        .try_reserve_attempt(&key, login_throttle::MAX_LOGIN_FAILURES, now)
        .await?
    {
        return Err(ApiError::TooManyRequests {
            text: TOO_MANY.to_string(),
            retry_after,
        });
    }
    if !web_account::verify_password(&body.current, &hash) {
        return Err(Refusal::Invalid(BAD_CURRENT.to_string()).into());
    }
    tenant.db.throttle_clear(&key).await?;
    let new_hash = web_account::hash_password(&body.new)?;
    let token = auth::new_session_token();
    let outcome = tenant
        .db
        .change_web_password(
            caller.user.id,
            &hash,
            &new_hash,
            caller.session.as_ref().map(|p| p.token_hash.as_str()),
            &auth::session_hash(&token),
            now,
            now + chrono::TimeDelta::days(auth::SESSION_DAYS),
        )
        .await?;
    if let Some(err) = change_password_refusal(outcome) {
        return Err(err);
    }
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, auth::session_cookie(&token))],
    ))
}

/// Отказ смены пароля по итогу транзакции; `None` — смена прошла.
fn change_password_refusal(outcome: ChangePasswordOutcome) -> Option<ApiError> {
    match outcome {
        ChangePasswordOutcome::Changed => None,
        ChangePasswordOutcome::NoAccount | ChangePasswordOutcome::NotServed => {
            Some(Refusal::NotFound(NO_WEB_LOGIN).into())
        }
        ChangePasswordOutcome::PasswordChanged => {
            Some(Refusal::Locked(PASSWORD_CHANGED).into())
        }
        ChangePasswordOutcome::SessionInvalid => Some(ApiError::Unauthorized(auth::NO_SESSION)),
    }
}

/// Привязка web-аккаунта к Telegram: одноразовая ссылка t.me/<бот>?start=link_<токен>.
pub async fn telegram_link(
    State(state): State<AppState>,
    caller: auth::Caller,
) -> Result<impl IntoResponse, ApiError> {
    if caller.user.id >= 0 {
        return Err(Refusal::Locked(ALREADY_LINKED).into());
    }
    // Привязка — запись от имени браузерной сессии; подпись Telegram для неё
    // не доказательство (и положительный id уже отклонён выше).
    let Some(session) = caller.session else {
        return Err(ApiError::Unauthorized(auth::NO_SESSION));
    };
    if state.db.login_by_user_id(caller.user.id).await?.is_none() {
        return Err(Refusal::NotFound(NO_WEB_LOGIN).into());
    }
    let me = match state.bot.get_me().await {
        Ok(me) => me,
        Err(_) => {
            log::error!("Не удалось узнать имя бота");
            return Err(ApiError::Internal(anyhow::anyhow!("Не удалось узнать имя бота")));
        }
    };
    // Слияние переносит все членства аккаунта в Telegram. Сессия (пароль)
    // одного кабинета не должна решать за другой: источник обязан состоять
    // ровно в кабинете, который его обслуживает. После ответа Bot API та же
    // транзакция с записью ссылки заново читает строку сессии: пока ждали,
    // её могли отозвать, а синтетический id — отдать другому аккаунту.
    // При принятии ссылки членство проверяется ещё раз: за её жизнь оно
    // могло появиться снова.
    let now = service::now_utc(&state.config);
    let token = invite::new_token();
    let issued = state
        .db
        .scoped(caller.tutor)
        .create_telegram_link_for_member(
            &token,
            caller.user.id,
            &session.token_hash,
            now,
            web_login::expires_at(now),
        )
        .await?;
    match issued {
        Ok(()) => {}
        Err(TelegramLinkIssue::SessionInvalid) => {
            return Err(ApiError::Unauthorized(auth::NO_SESSION));
        }
        Err(TelegramLinkIssue::Shared) => {
            return Err(Refusal::Locked(SHARED_IDENTITY).into());
        }
    }
    Ok(axum::Json(serde_json::json!({
        "token": token,
        "url": invite::link(me.username(), &format!("link_{token}")),
    })))
}

/// Экран входа: включён ли вход по ссылке бота и имя бота для кнопки и виджета.
pub async fn info(State(state): State<AppState>) -> impl IntoResponse {
    let enabled = state.config.site_url.is_some();
    let bot_username = if enabled {
        match state.bot.get_me().await {
            Ok(me) => Some(me.username().to_string()),
            Err(_) => {
                log::error!("Не удалось узнать имя бота");
                None
            }
        }
    } else {
        None
    };
    axum::Json(serde_json::json!({ "enabled": enabled, "bot_username": bot_username }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Configs};
    use crate::web::{
        auth::{self, BAD_AUTH, EXPIRED, MAX_AGE_SECS, MAX_FUTURE_SKEW_SECS, NO_SESSION, STRANGER},
        extract::BAD_REQUEST,
        testing::{self, BOT_USERNAME, TOKEN, TUTOR_ID},
    };
    use crate::{invite, service::people::SHARED_PASSWORD, web_login};
    use axum::{body::Body, http::Method};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use tower::ServiceExt;

    async fn tutor_session(app: &testing::TestApp) -> String {
        app.state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        auth::issue_session(
            &app.state.db,
            TUTOR_ID,
            crate::service::now_utc(&app.state.config),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn logout_deletes_session_and_clears_cookie() {
        let app = testing::app("auth-logout").await;
        let token = tutor_session(&app).await;
        let cookie = format!("session={token}");

        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/logout",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::clear_session_cookie()
        );

        // Та же cookie больше не работает.
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );

        // Повторный выход, выход без cookie и с неизвестной cookie — всегда 204.
        for cookie in [Some(cookie.as_str()), None, Some("session=unknown")] {
            let (status, headers, bytes) = testing::call_cookie(
                &app.router,
                Method::POST,
                "/api/auth/logout",
                cookie,
                None,
                Vec::new(),
            )
            .await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert!(bytes.is_empty());
            assert_eq!(
                headers["set-cookie"].to_str().unwrap(),
                auth::clear_session_cookie()
            );
        }
    }

    #[tokio::test]
    async fn logout_keeps_other_sessions() {
        let app = testing::app("auth-logout-other").await;
        let a = tutor_session(&app).await;
        let b = auth::issue_session(
            &app.state.db,
            TUTOR_ID,
            crate::service::now_utc(&app.state.config),
        )
        .await
        .unwrap();

        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/logout",
            Some(&format!("session={a}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Умирает только названная сессия, остальные живут.
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={b}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn logout_bearer_deletes_session() {
        let app = testing::app("auth-logout-bearer").await;
        let token = tutor_session(&app).await;

        let (status, _, _) = call_bearer(&app.router, Method::GET, "/api/me", Some(&token)).await;
        assert_eq!(status, StatusCode::OK);

        let (status, headers, bytes) =
            call_bearer(&app.router, Method::POST, "/api/auth/logout", Some(&token)).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::clear_session_cookie()
        );

        // Тот же Bearer больше не работает.
        let (status, _, bytes) = call_bearer(&app.router, Method::GET, "/api/me", Some(&token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );

        // Выход с неизвестным Bearer — тоже всегда 204.
        let (status, headers, bytes) =
            call_bearer(&app.router, Method::POST, "/api/auth/logout", Some("unknown")).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::clear_session_cookie()
        );
    }

    #[tokio::test]
    async fn logout_bearer_precedence() {
        let app = testing::app("auth-logout-bearer-prec").await;
        let a = tutor_session(&app).await;
        let b = auth::issue_session(
            &app.state.db,
            TUTOR_ID,
            crate::service::now_utc(&app.state.config),
        )
        .await
        .unwrap();

        // Bearer и cookie вместе: умирает сессия, названная в Bearer.
        let request = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/auth/logout")
            .header("authorization", format!("Bearer {a}"))
            .header("cookie", format!("session={b}"))
            .body(Body::empty())
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        let (status, _, bytes) = call_bearer(&app.router, Method::GET, "/api/me", Some(&a)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={b}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    /// Тело виджета с подписью: `id`/`auth_date` — числа, остальные поля — строки.
    fn widget_body(fields: &[(&str, &str)], token: &str) -> Value {
        let hash = testing::sign_widget(fields, token);
        let mut body = serde_json::Map::new();
        for (k, v) in fields {
            let value = match *k {
                "id" | "auth_date" => json!(v.parse::<i64>().unwrap()),
                _ => json!(v),
            };
            body.insert((*k).to_string(), value);
        }
        body.insert("hash".to_string(), json!(hash));
        Value::Object(body)
    }

    async fn post_widget(
        router: &axum::Router,
        body: &Value,
    ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
        testing::call_cookie(
            router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await
    }

    /// Сырой токен сессии из заголовка Set-Cookie.
    fn session_token(headers: &axum::http::HeaderMap) -> String {
        let cookie = headers["set-cookie"].to_str().unwrap();
        cookie.strip_prefix("session=").unwrap().split(';').next().unwrap().to_string()
    }

    /// Кабинет, записанный в строке сессии.
    async fn stored_session_tutor(app: &testing::TestApp, token: &str) -> Option<i64> {
        let now = crate::service::now_utc(&app.state.config);
        app.state
            .db
            .session_viewer(&auth::session_hash(token), now)
            .await
            .unwrap()
            .unwrap()
            .stored_tutor
    }

    #[tokio::test]
    async fn session_stores_tutor() {
        let app = testing::app("auth-session-stores-tutor").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let id = TUTOR_ID.to_string();
        let body = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            stored_session_tutor(&app, &session_token(&headers)).await,
            Some(TUTOR_ID)
        );
    }

    #[tokio::test]
    async fn widget_login_tutor() {
        let app = testing::app("auth-widget-tutor").await;
        let state = &app.state;
        let now = chrono::Utc::now().timestamp().to_string();
        let id = TUTOR_ID.to_string();
        let fields = [
            ("auth_date", now.as_str()),
            ("first_name", testing::FIRST_NAME),
            ("id", id.as_str()),
            ("last_name", testing::LAST_NAME),
            ("username", "anna_tutor"),
        ];
        let body = widget_body(&fields, TOKEN);
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&token)
        );

        // Выданная cookie работает на существующих маршрутах.
        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "tutor");
        assert_eq!(me["name"], "Анна Петрова");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/students",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        let user = state.db.user_by_id(TUTOR_ID).await.unwrap().unwrap();
        assert_eq!(user.name, "Анна Петрова");
        assert_eq!(user.username.as_deref(), Some("anna_tutor"));
        assert_eq!(
            state
                .db
                .session_user(
                    &auth::session_hash(&token),
                    crate::service::now_utc(&state.config)
                )
                .await
                .unwrap(),
            Some(TUTOR_ID)
        );

        // Второй вход: только обязательные поля, необязательные — явные null (не подписаны).
        let mut minimal = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );
        minimal["last_name"] = json!(null);
        minimal["username"] = json!(null);
        minimal["photo_url"] = json!(null);
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            minimal.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&session_token(&headers))
        );
    }

    #[tokio::test]
    async fn widget_login_student() {
        let app = testing::app("auth-widget-student").await;
        let state = &app.state;
        testing::student(&state.db, 42, "Маша").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let fields = [
            ("auth_date", now.as_str()),
            ("first_name", "Мария"),
            ("id", "42"),
            ("last_name", "Иванова"),
            ("username", "masha"),
        ];
        let body = widget_body(&fields, TOKEN);
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);

        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "student");
        // Имя ученика в /api/me берётся из students.name — виджет его не трогает.
        assert_eq!(me["name"], "Маша");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/my",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Строка users обновлена: имя из виджета, username из виджета.
        let user = state.db.user_by_id(42).await.unwrap().unwrap();
        assert_eq!(user.name, "Мария Иванова");
        assert_eq!(user.username.as_deref(), Some("masha"));
        assert_eq!(
            state
                .db
                .session_user(
                    &auth::session_hash(&token),
                    crate::service::now_utc(&state.config)
                )
                .await
                .unwrap(),
            Some(42)
        );
    }

    /// Вход ученика пишет в сессию кабинет ученика, а не id ученика.
    #[tokio::test]
    async fn widget_login_picks_active_tutor() {
        let app = testing::app("auth-widget-picks-tutor").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let body = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", "Мария"),
                ("id", "42"),
            ],
            TOKEN,
        );
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_eq!(
            stored_session_tutor(&app, &session_token(&headers)).await,
            Some(TUTOR_ID)
        );
    }

    /// Виджет не выдаёт cookie в кабинет, который выбрала только старая
    /// неоднозначная строка: активного членства там нет.
    #[tokio::test]
    async fn widget_refuses_legacy_selection_without_membership() {
        let app = testing::app("auth-widget-unserved").await;
        legacy_selection_without_membership(&app, 42).await;
        let now = chrono::Utc::now().timestamp().to_string();
        let body = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", "Без членства"),
                ("id", "42"),
            ],
            TOKEN,
        );
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn widget_login_stays_closed_with_flag_on() {
        let app = testing::app_with_registration("auth-widget-flag-on").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let body = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", "777"),
            ],
            TOKEN,
        );
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram",
            None,
            Some("application/json"),
            body.to_string().into_bytes(),
        )
        .await;

        // Виджет — вход на сайт: открытый флаг не делает его регистрацией.
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert!(app.state.db.user_by_id(777).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn widget_stranger() {
        let app = testing::app("auth-widget-stranger").await;
        let state = &app.state;
        let now = chrono::Utc::now().timestamp().to_string();
        async fn post_stranger(
            router: &axum::Router,
            id: &str,
            now: &str,
        ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
            let body = widget_body(
                &[("auth_date", now), ("first_name", "Гость"), ("id", id)],
                TOKEN,
            );
            testing::call_cookie(
                router,
                Method::POST,
                "/api/auth/telegram",
                None,
                Some("application/json"),
                body.to_string().into_bytes(),
            )
            .await
        }

        // Посторонний: 403 без сессии и без строки users (роль проверяется до upsert).
        let (status, headers, bytes) = post_stranger(&app.router, "777", &now).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert!(state.db.user_by_id(777).await.unwrap().is_none());

        // Деактивированный ученик — тоже посторонний.
        testing::student(&state.db, 43, "Пётр").await;
        state.db.deactivate_student(43).await.unwrap();
        let (status, headers, bytes) = post_stranger(&app.router, "43", &now).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn widget_rejections() {
        let app = testing::app("auth-widget-bad").await;
        let now = chrono::Utc::now().timestamp();
        let now_str = now.to_string();
        let id = TUTOR_ID.to_string();
        let fields = [
            ("auth_date", now_str.as_str()),
            ("first_name", testing::FIRST_NAME),
            ("id", id.as_str()),
        ];
        let good = widget_body(&fields, TOKEN);
        let variant = |key: &str, value: Value| {
            let mut body = good.clone();
            body[key] = value;
            body
        };
        let missing = |key: &str| {
            let mut body = good.clone();
            body.as_object_mut().unwrap().remove(key);
            body
        };
        let bytes = |v: &Value| v.to_string().into_bytes();
        let bad_request = json!({ "error": BAD_REQUEST });
        let mut cases: Vec<(Option<&str>, Vec<u8>, StatusCode, Value)> = vec![
            (Some("application/json"), b"{".to_vec(), StatusCode::BAD_REQUEST, bad_request.clone()),
            (Some("application/json"), Vec::new(), StatusCode::BAD_REQUEST, bad_request.clone()),
            (Some("text/plain"), bytes(&good), StatusCode::BAD_REQUEST, bad_request.clone()),
            (None, bytes(&good), StatusCode::BAD_REQUEST, bad_request.clone()),
        ];
        for key in ["hash", "id", "first_name", "auth_date"] {
            cases.push((
                Some("application/json"),
                bytes(&missing(key)),
                StatusCode::BAD_REQUEST,
                bad_request.clone(),
            ));
        }
        // Числовые поля строками — не та форма тела.
        cases.push((
            Some("application/json"),
            bytes(&variant("id", json!("1"))),
            StatusCode::BAD_REQUEST,
            bad_request.clone(),
        ));
        cases.push((
            Some("application/json"),
            bytes(&variant("auth_date", json!(now_str))),
            StatusCode::BAD_REQUEST,
            bad_request,
        ));
        // Подпись не сошлась.
        let bad_auth = json!({ "error": BAD_AUTH });
        cases.push((
            Some("application/json"),
            bytes(&variant("first_name", json!("Другое"))),
            StatusCode::UNAUTHORIZED,
            bad_auth.clone(),
        ));
        cases.push((
            Some("application/json"),
            bytes(&widget_body(&fields, "0:other")),
            StatusCode::UNAUTHORIZED,
            bad_auth.clone(),
        ));
        cases.push((
            Some("application/json"),
            bytes(&variant("hash", json!("zz"))),
            StatusCode::UNAUTHORIZED,
            bad_auth,
        ));
        // Подпись верная, но auth_date устарел.
        let stale = (now - MAX_AGE_SECS - 10).to_string();
        let stale_body = widget_body(
            &[
                ("auth_date", stale.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );
        cases.push((
            Some("application/json"),
            bytes(&stale_body),
            StatusCode::UNAUTHORIZED,
            json!({ "error": EXPIRED }),
        ));

        for (content_type, body, expected_status, expected_json) in cases {
            let (status, headers, bytes) = testing::call_cookie(
                &app.router,
                Method::POST,
                "/api/auth/telegram",
                None,
                content_type,
                body,
            )
            .await;
            assert_eq!(status, expected_status, "{expected_json}");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                expected_json
            );
            assert!(headers.get("set-cookie").is_none());
        }
    }

    #[tokio::test]
    async fn widget_replay_is_rejected() {
        let app = testing::app("auth-widget-replay").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let id = TUTOR_ID.to_string();
        let body = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );

        let (status, headers, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert!(headers.get("set-cookie").is_some());

        let (status, headers, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": BAD_AUTH })
        );
        assert!(headers.get("set-cookie").is_none());
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM widget_logins")
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn widget_not_served_does_not_burn_proof() {
        let app = testing::app("auth-widget-not-served").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let body = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", "Маша"),
                ("id", "42"),
            ],
            TOKEN,
        );

        let (status, headers, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert!(app.state.db.user_by_id(42).await.unwrap().is_none());
        for table in ["widget_logins", "sessions"] {
            assert_eq!(
                app.state
                    .db
                    .scalar_test_sql(&format!("SELECT COUNT(*) FROM {table}"))
                    .await
                    .unwrap(),
                0,
                "{table}"
            );
        }

        testing::student(&app.state.db, 42, "Маша").await;
        let (status, headers, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert!(headers.get("set-cookie").is_some());

        let (status, headers, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": BAD_AUTH })
        );
        assert!(headers.get("set-cookie").is_none());
        for table in ["widget_logins", "sessions"] {
            assert_eq!(
                app.state
                    .db
                    .scalar_test_sql(&format!("SELECT COUNT(*) FROM {table}"))
                    .await
                    .unwrap(),
                1,
                "{table}"
            );
        }
    }

    #[tokio::test]
    async fn widget_rejects_future_auth_date() {
        let app = testing::app("auth-widget-future").await;
        let future = (chrono::Utc::now().timestamp() + MAX_FUTURE_SKEW_SECS + 60).to_string();
        let id = TUTOR_ID.to_string();
        let body = widget_body(
            &[
                ("auth_date", future.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", id.as_str()),
            ],
            TOKEN,
        );

        let (status, headers, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": EXPIRED })
        );
        assert!(headers.get("set-cookie").is_none());
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM widget_logins")
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn widget_replay_matches_invalid_signature_response() {
        let app = testing::app("auth-widget-replay-shape").await;
        let now = chrono::Utc::now().timestamp().to_string();
        let id = TUTOR_ID.to_string();
        let fields = [
            ("auth_date", now.as_str()),
            ("first_name", testing::FIRST_NAME),
            ("id", id.as_str()),
        ];
        let body = widget_body(&fields, TOKEN);
        let (status, _, bytes) = post_widget(&app.router, &body).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());

        let (replay_status, replay_headers, replay_bytes) = post_widget(&app.router, &body).await;
        let invalid = widget_body(&fields, "0:other");
        let (invalid_status, invalid_headers, invalid_bytes) =
            post_widget(&app.router, &invalid).await;
        assert_eq!(replay_status, StatusCode::UNAUTHORIZED);
        assert_eq!(replay_status, invalid_status);
        assert_eq!(replay_bytes, invalid_bytes);
        assert_eq!(
            serde_json::from_slice::<Value>(&replay_bytes).unwrap(),
            json!({ "error": BAD_AUTH })
        );
        assert!(replay_headers.get("set-cookie").is_none());
        assert!(invalid_headers.get("set-cookie").is_none());
        let text = String::from_utf8(replay_bytes.to_vec()).unwrap();
        assert!(!text.contains(&TUTOR_ID.to_string()));
        assert!(!text.contains(testing::FIRST_NAME));
    }

    /// Свежая ссылка входа для пользователя; возвращает токен.
    async fn web_login_token(app: &testing::TestApp, user_id: i64) -> String {
        let now = crate::service::now_utc(&app.state.config);
        let token = invite::new_token();
        app.state
            .db
            .create_web_login(&token, user_id, now, web_login::expires_at(now))
            .await
            .unwrap();
        token
    }

    /// Пользователь без активного членства, но с сохранённым кабинетом:
    /// `legacy_ambiguous` заставляет правило 5 выбрать его, хотя сессию в этом
    /// кабинете выдавать нельзя.
    async fn legacy_selection_without_membership(app: &testing::TestApp, user_id: i64) {
        app.state
            .db
            .upsert_user(&User {
                id: user_id,
                username: None,
                name: "Без членства".into(),
            })
            .await
            .unwrap();
        app.state
            .db
            .exec_test_sql(&format!(
                "UPDATE users SET role = NULL, legacy_ambiguous = 1,
                        active_tutor_id = {TUTOR_ID} WHERE id = {user_id}"
            ))
            .await
            .unwrap();
    }

    async fn post_link(
        router: &axum::Router,
        token: &str,
    ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
        testing::call_cookie(
            router,
            Method::POST,
            "/api/auth/link",
            None,
            Some("application/json"),
            json!({ "token": token }).to_string().into_bytes(),
        )
        .await
    }

    async fn post_password(
        router: &axum::Router,
        login: &str,
        password: &str,
    ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
        testing::call_cookie(
            router,
            Method::POST,
            "/api/auth/password",
            None,
            Some("application/json"),
            json!({ "login": login, "password": password }).to_string().into_bytes(),
        )
        .await
    }

    /// Запрос с `Authorization: Bearer …` вместо cookie.
    async fn call_bearer(
        router: &axum::Router,
        method: Method,
        uri: &str,
        token: Option<&str>,
    ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
        let mut request = axum::http::Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, bytes)
    }

    /// Вход по паролю через доверенный loopback-прокси: `x-forwarded-for`
    /// задаёт ключ `ip:<ip>`.
    async fn post_password_from_trusted_proxy(
        router: &axum::Router,
        ip: &str,
        login: &str,
        password: &str,
    ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
        let body = json!({ "login": login, "password": password }).to_string();
        let mut request = axum::http::Request::builder()
            .method(Method::POST)
            .uri("/api/auth/password")
            .header("content-type", "application/json")
            .header("x-forwarded-for", ip)
            .body(Body::from(body))
            .unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                50000,
            ))));
        let response = router.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
        (parts.status, parts.headers, bytes)
    }

    fn retry_after(headers: &axum::http::HeaderMap) -> i64 {
        headers["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap()
    }

    #[tokio::test]
    async fn password_lockout_after_five_failures() {
        let app = testing::app("auth-password-lockout").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let bad_credentials = json!({ "error": BAD_CREDENTIALS });

        for _ in 0..5 {
            let (status, headers, bytes) =
                post_password(&app.router, &web.login, "непароль").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                bad_credentials
            );
            assert!(headers.get("set-cookie").is_none());
        }

        // Шестая неудача — блокировка с Retry-After в пределах окна.
        let (status, headers, bytes) = post_password(&app.router, &web.login, "непароль").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": TOO_MANY })
        );
        assert!((1..=900).contains(&retry_after(&headers)));
        assert!(headers.get("set-cookie").is_none());

        // Верный пароль, пока счётчик логина не истёк, тоже не пускает.
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn password_success_clears_failures() {
        let app = testing::app("auth-password-clear").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();

        for _ in 0..4 {
            let (status, _, bytes) = post_password(&app.router, &web.login, "непароль").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": BAD_CREDENTIALS })
            );
        }
        let (status, _, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Успех очистил счётчик логина: одна новая ошибка — снова 401, не 429.
        let (status, _, _) = post_password(&app.router, &web.login, "непароль").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn password_ip_limit_and_header() {
        let app = testing::app("auth-password-ip").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let ip = "203.0.113.7";

        // Двадцать разных неизвестных логинов с одного IP — все 401.
        for n in 1..=20 {
            let login = format!("700000000{n:02}");
            let (status, _, _) =
                post_password_from_trusted_proxy(&app.router, ip, &login, "пароль").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{login}");
        }

        // Двадцать первая попытка, даже с верными данными, — 429 и Retry-After.
        let (status, headers, bytes) =
            post_password_from_trusted_proxy(&app.router, ip, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": TOO_MANY })
        );
        assert!((1..=900).contains(&retry_after(&headers)));
        assert!(headers.get("set-cookie").is_none());

        // Другой IP — своё ведро: верные данные пускают.
        let (status, headers, _) = post_password_from_trusted_proxy(
            &app.router,
            "203.0.113.8",
            &web.login,
            &web.password,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(headers.get("set-cookie").is_some());
    }

    #[tokio::test]
    async fn untrusted_peer_cannot_select_ip_bucket_with_headers() {
        let app = testing::app("auth-password-spoof").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let peer = std::net::SocketAddr::from(([198, 51, 100, 9], 50000));

        async fn post_from_untrusted(
            router: &axum::Router,
            peer: std::net::SocketAddr,
            xff: &str,
            cf: &str,
            login: &str,
            password: &str,
        ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
            let body = json!({ "login": login, "password": password }).to_string();
            let mut request = axum::http::Request::builder()
                .method(Method::POST)
                .uri("/api/auth/password")
                .header("content-type", "application/json")
                .header("x-forwarded-for", xff)
                .header("cf-connecting-ip", cf)
                .body(Body::from(body))
                .unwrap();
            request
                .extensions_mut()
                .insert(axum::extract::ConnectInfo(peer));
            let response = router.clone().oneshot(request).await.unwrap();
            let (parts, body) = response.into_parts();
            let bytes = axum::body::to_bytes(body, usize::MAX).await.unwrap();
            (parts.status, parts.headers, bytes)
        }

        for n in 1..=20 {
            let login = format!("700000001{n:02}");
            let (status, _, _) = post_from_untrusted(
                &app.router,
                peer,
                &format!("203.0.113.{n}"),
                &format!("198.51.100.{n}"),
                &login,
                "пароль",
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{login}");
        }

        // Двадцать первая попытка с верными данными и свежими подставными
        // заголовками упирается в общий ключ настоящего peer-адреса.
        let (status, headers, bytes) = post_from_untrusted(
            &app.router,
            peer,
            "203.0.113.200",
            "198.51.100.200",
            &web.login,
            &web.password,
        )
        .await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": TOO_MANY })
        );
        assert!((1..=900).contains(&retry_after(&headers)));
        assert!(headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn password_unknown_login_counts() {
        let app = testing::app("auth-password-unknown").await;
        let login = "70000000000";
        for _ in 0..5 {
            let (status, _, bytes) = post_password(&app.router, login, "пароль").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": BAD_CREDENTIALS })
            );
        }
        let (status, _, _) = post_password(&app.router, login, "пароль").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }

    /// POST /api/auth/password/change с cookie и JSON-телом.
    async fn post_change(
        router: &axum::Router,
        cookie: &str,
        current: &str,
        new: &str,
    ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
        testing::call_cookie(
            router,
            Method::POST,
            "/api/auth/password/change",
            Some(cookie),
            Some("application/json"),
            json!({ "current": current, "new": new }).to_string().into_bytes(),
        )
        .await
    }

    #[tokio::test]
    async fn password_change_success() {
        let app = testing::app("auth-password-change").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();

        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let old_token = session_token(&headers);
        let old_cookie = format!("session={old_token}");

        let new_password = "новыйпароль123";
        let (status, headers, bytes) =
            post_change(&app.router, &old_cookie, &web.password, new_password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let new_token = session_token(&headers);
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&new_token)
        );
        assert_ne!(new_token, old_token);
        // Замена сессии пишется в кабинет вызывающего.
        assert_eq!(
            stored_session_tutor(&app, &new_token).await,
            Some(TUTOR_ID)
        );

        // Старая cookie умерла в той же транзакции, новая работает.
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&old_cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );
        let new_cookie = format!("session={new_token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&new_cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap()["login"],
            "79991234567"
        );

        // Новый пароль пускает, старый — нет.
        let (status, _, _) = post_password(&app.router, &web.login, new_password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, bytes) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": BAD_CREDENTIALS })
        );
    }

    #[tokio::test]
    async fn password_change_success_clears_failures() {
        let app = testing::app("auth-password-change-clear").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        for _ in 0..4 {
            let (status, _, _) =
                post_change(&app.router, &cookie, "неверный", "новыйпароль").await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        }
        let (status, headers, _) =
            post_change(&app.router, &cookie, &web.password, "новыйпароль123").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let new_cookie = format!("session={}", session_token(&headers));

        // Успешная смена очистила счётчик: новая ошибка снова 422, не 429.
        let (status, _, bytes) =
            post_change(&app.router, &new_cookie, "неверный", "ещёодинпароль").await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": BAD_CURRENT })
        );
    }

    #[tokio::test]
    async fn password_change_parent_succeeds() {
        let app = testing::app("auth-password-change-parent").await;
        let web = app
            .state
            .db
            .create_web_parent("Ольга", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        let new_password = "новыйпароль123";
        let (status, headers, _) =
            post_change(&app.router, &cookie, &web.password, new_password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(headers.get("set-cookie").is_some());

        let (status, _, _) = post_password(&app.router, &web.login, new_password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn password_change_outcome_mapping() {
        assert!(change_password_refusal(ChangePasswordOutcome::Changed).is_none());
        let cases = [
            (ChangePasswordOutcome::NoAccount, StatusCode::NOT_FOUND, NO_WEB_LOGIN),
            (ChangePasswordOutcome::NotServed, StatusCode::NOT_FOUND, NO_WEB_LOGIN),
            (ChangePasswordOutcome::PasswordChanged, StatusCode::CONFLICT, PASSWORD_CHANGED),
            (ChangePasswordOutcome::SessionInvalid, StatusCode::UNAUTHORIZED, NO_SESSION),
        ];
        for (outcome, status, text) in cases {
            let err = change_password_refusal(outcome).unwrap();
            assert_eq!(err.status(), status);
            let response = err.into_response();
            assert_eq!(response.status(), status);
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": text })
            );
        }
    }

    #[tokio::test]
    async fn password_change_revalidates_initiating_session() {
        let app = testing::app("auth-password-change-session").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let user = auth::InitUser {
            id: web.student.user_id,
            first_name: "Маша".into(),
            last_name: None,
        };
        let role = crate::bot::role::Role::Tutor;
        let caller = auth::Caller {
            user: user.clone(),
            role: role.clone(),
            tutor: TUTOR_ID,
            config: app.state.config.clone(),
            db: app.state.db.scoped(TUTOR_ID),
            session: Some(auth::SessionProof { token_hash: "missing".into() }),
        };
        let tenant = auth::Tenant {
            tutor: TUTOR_ID,
            config: app.state.config.clone(),
            db: app.state.db.scoped(TUTOR_ID),
            user: user.clone(),
            role,
        };
        let err = change_password(
            caller,
            tenant,
            ApiJson(ChangePasswordBody {
                current: web.password.clone(),
                new: "новыйпароль123".into(),
            }),
        )
        .await
        .err()
        .expect("исчезнувшая сессия должна отказать");
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
        let response = err.into_response();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );
        // Пароль и сессии не изменились.
        let stored = app
            .state
            .db
            .web_password_hash(web.student.user_id)
            .await
            .unwrap()
            .unwrap();
        assert!(web_account::verify_password(&web.password, &stored));
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn password_change_from_signed_init_data() {
        let app = testing::app("auth-password-change-tma").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            "/api/auth/password/change",
            Some(web.student.user_id),
            Some("application/json"),
            json!({ "current": web.password, "new": "новыйпароль123" })
                .to_string()
                .into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);
        assert_eq!(stored_session_tutor(&app, &token).await, Some(TUTOR_ID));

        // Старый пароль больше не пускает, новый — да.
        let (status, _, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let (status, _, _) = post_password(&app.router, &web.login, "новыйпароль123").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn password_change_rejections() {
        let app = testing::app("auth-password-change-reject").await;

        // Репетитор и Telegram-ученик: входа по паролю нет.
        let tutor = tutor_session(&app).await;
        let (status, _, bytes) =
            post_change(&app.router, &format!("session={tutor}"), "старый", "новыйпароль").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_WEB_LOGIN })
        );

        testing::student(&app.state.db, 42, "Маша").await;
        assert_eq!(
            testing::call(
                &app.router,
                Method::POST,
                "/api/auth/password/change",
                Some(42),
                Some(json!({ "current": "старый", "new": "новыйпароль" })),
            )
            .await,
            (StatusCode::NOT_FOUND, json!({ "error": NO_WEB_LOGIN }))
        );

        // Web-ученик: отдельные отказы на каждый вид ошибки.
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        // Четыре неверных текущих: счётчик user:<id> доходит до 4 из 5.
        for _ in 0..4 {
            let (status, _, bytes) =
                post_change(&app.router, &cookie, "неверный", "новыйпароль").await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": BAD_CURRENT })
            );
        }

        // Ошибки длины и совпадения — 422, но неудач не добавляют: иначе после
        // четырёх неверных текущих счётчик дорос бы до 7 и верная смена упала бы
        // в 429, а не прошла.
        for len in [7usize, 129] {
            let new = "а".repeat(len);
            let (status, _, bytes) = post_change(&app.router, &cookie, &web.password, &new).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{len}");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": BAD_NEW_PASSWORD })
            );
        }

        let (status, _, bytes) =
            post_change(&app.router, &cookie, &web.password, &web.password).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": SAME_PASSWORD })
        );

        // Битая форма — 400, и она ничего не считает.
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/password/change",
            Some(&cookie),
            Some("application/json"),
            b"{".to_vec(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": BAD_REQUEST })
        );

        // Без авторизации — 401.
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/password/change",
            None,
            Some("application/json"),
            json!({ "current": "старый", "new": "новыйпароль" }).to_string().into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Счётчик всё ещё 4 из 5: верная смена проходит, а не упирается в лимит.
        let (status, _, _) =
            post_change(&app.router, &cookie, &web.password, "новыйпароль123").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn password_change_throttle() {
        let app = testing::app("auth-password-change-throttle").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        for _ in 0..5 {
            let (status, _, bytes) = post_change(&app.router, &cookie, "неверный", "новыйпароль").await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": BAD_CURRENT })
            );
        }

        // Шестая неудача — 429 с Retry-After.
        let (status, headers, bytes) =
            post_change(&app.router, &cookie, "неверный", "новыйпароль").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": TOO_MANY })
        );
        assert!((1..=900).contains(&retry_after(&headers)));

        // Заблокированный пользователь получает 429 и на невалидный новый пароль:
        // лимит проверяется раньше длины и совпадения.
        let (status, _, bytes) =
            post_change(&app.router, &cookie, "неверный", "коротко").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": TOO_MANY })
        );

        // Верный текущий, пока счётчик не истёк, тоже не пускает.
        let (status, _, _) =
            post_change(&app.router, &cookie, &web.password, "новыйпароль123").await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn telegram_link_route() {
        let app = testing::app_with_api("auth-tg-link", testing::telegram_stub().await).await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram/link",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = serde_json::from_slice::<Value>(&bytes).unwrap();
        let token = body["token"].as_str().unwrap();
        assert_eq!(token.len(), 20);
        assert!(token.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_eq!(
            body["url"],
            format!("https://t.me/{BOT_USERNAME}?start=link_{token}")
        );

        // Токен создан для web-аккаунта и принимается как обычно.
        let now = crate::service::now_utc(&app.state.config);
        let tg = User {
            id: 42,
            username: None,
            name: "Маша TG".into(),
        };
        assert_eq!(
            app.state.db.accept_telegram_link(token, &tg, now).await.unwrap(),
            Ok(())
        );
        assert!(app.state.db.student_by_user_id(42).await.unwrap().is_some());
    }

    /// Сессия пароля одного кабинета не выдаёт глобальную привязку, если
    /// аккаунт уже состоит в другом кабинете.
    #[tokio::test]
    async fn telegram_link_refuses_shared_identity() {
        let app =
            testing::app_with_api("auth-tg-link-shared", testing::telegram_stub().await).await;
        let other = testing::second_tutor(&app).await;
        let web = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        app.state
            .db
            .scoped(other)
            .add_student(web.student.user_id, "Маша", None)
            .await
            .unwrap();

        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram/link",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": SHARED_IDENTITY })
        );
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM telegram_links")
                .await
                .unwrap(),
            0
        );
    }

    /// Ссылка выдана при одном членстве, второе появилось до принятия: слияние
    /// отказывает в транзакции принятия, токен не тратится.
    #[tokio::test]
    async fn telegram_link_refuses_membership_added_after_issue() {
        let app = testing::app_with_api("auth-tg-link-late", testing::telegram_stub().await).await;
        let other = testing::second_tutor(&app).await;
        let web = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram/link",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = serde_json::from_slice::<Value>(&bytes).unwrap();
        let token = body["token"].as_str().unwrap();
        let link_pin = app.state.db.telegram_link_tutor(token).await.unwrap();
        assert_eq!(link_pin, Some(Some(TUTOR_ID)));

        app.state
            .db
            .scoped(other)
            .add_student(web.student.user_id, "Маша", None)
            .await
            .unwrap();

        let now = crate::service::now_utc(&app.state.config);
        let tg = User { id: 42, username: None, name: "Маша TG".into() };
        assert_eq!(
            app.state
                .db
                .accept_telegram_link(token, &tg, now)
                .await
                .unwrap(),
            Err(crate::db::TelegramLinkError::Shared)
        );
        assert!(app.state.db.user_by_id(42).await.unwrap().is_none());
        assert!(app
            .state
            .db
            .scoped(TUTOR_ID)
            .student_by_user_id(-1)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM telegram_links WHERE used_at IS NOT NULL")
                .await
                .unwrap(),
            0
        );
    }

    /// Второе членство появляется, пока маршрут ждёт ответ Bot API: проверка
    /// и запись ссылки одной транзакцией после ожидания видят его и отказывают.
    #[tokio::test]
    async fn telegram_link_refuses_membership_added_during_bot_lookup() {
        use tokio::sync::Notify;

        let reached = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let hit = reached.clone();
        let go = release.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stub = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let hit = hit.clone();
            let go = go.clone();
            async move {
                if uri.path().to_ascii_lowercase().ends_with("/getme") {
                    hit.notify_one();
                    go.notified().await;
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
                } else {
                    (StatusCode::NOT_FOUND, "stub").into_response()
                }
            }
        });
        tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
        let api = url::Url::parse(&format!("http://{addr}/")).unwrap();

        let app = testing::app_with_api("auth-tg-link-race", api).await;
        let other = testing::second_tutor(&app).await;
        let web = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));

        let router = app.router.clone();
        let request = tokio::spawn(async move {
            testing::call_cookie(
                &router,
                Method::POST,
                "/api/auth/telegram/link",
                Some(&cookie),
                None,
                Vec::new(),
            )
            .await
        });
        reached.notified().await;
        app.state
            .db
            .scoped(other)
            .add_student(web.student.user_id, "Маша", None)
            .await
            .unwrap();
        release.notify_one();
        let (status, _, bytes) = request.await.unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": SHARED_IDENTITY })
        );
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM telegram_links")
                .await
                .unwrap(),
            0
        );
    }

    /// Пока маршрут ждёт ответ Bot API, исходную сессию отзывает привязка к
    /// Telegram, а освободившийся синтетический id -1 занимает другой ученик
    /// того же кабинета. Маршрут не выдаёт ссылку новому аккаунту: строка
    /// сессии перечитывается в транзакции записи и уже принадлежит 42.
    #[tokio::test]
    async fn telegram_link_refuses_recycled_session_identity() {
        use tokio::sync::Notify;

        let reached = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let hit = reached.clone();
        let go = release.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stub = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let hit = hit.clone();
            let go = go.clone();
            async move {
                if uri.path().to_ascii_lowercase().ends_with("/getme") {
                    hit.notify_one();
                    go.notified().await;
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
                } else {
                    (StatusCode::NOT_FOUND, "stub").into_response()
                }
            }
        });
        tokio::spawn(async move { axum::serve(listener, stub).await.unwrap() });
        let api = url::Url::parse(&format!("http://{addr}/")).unwrap();

        let app = testing::app_with_api("auth-tg-link-recycled", api).await;
        let web = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let token = session_token(&headers);
        let cookie = format!("session={token}");
        let session_hash = auth::session_hash(&token);

        let router = app.router.clone();
        let request = tokio::spawn(async move {
            testing::call_cookie(
                &router,
                Method::POST,
                "/api/auth/telegram/link",
                Some(&cookie),
                None,
                Vec::new(),
            )
            .await
        });
        reached.notified().await;

        // Служебная привязка -1 к Telegram 42 переносит сессию на 42; новый
        // ученик того же кабинета получает освободившийся id -1.
        let now = crate::service::now_utc(&app.state.config);
        app.state
            .db
            .scoped(TUTOR_ID)
            .create_telegram_link(
                "sim-link",
                web.student.user_id,
                now,
                web_login::expires_at(now),
            )
            .await
            .unwrap();
        let tg = User { id: 42, username: None, name: "Маша TG".into() };
        assert_eq!(
            app.state
                .db
                .accept_telegram_link("sim-link", &tg, now)
                .await
                .unwrap(),
            Ok(())
        );
        let other = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Петя", None, "89991234568")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(other.student.user_id, web.student.user_id);
        assert_ne!(other.student.id, web.student.id);
        assert_eq!(
            app.state
                .db
                .session_user(&session_hash, crate::service::now_utc(&app.state.config))
                .await
                .unwrap(),
            Some(42)
        );

        release.notify_one();
        let (status, _, bytes) = request.await.unwrap();
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );
        // Единственная строка — использованная служебная ссылка; маршрут не
        // записал ссылку ни исходному, ни новому аккаунту.
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM telegram_links")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM telegram_links WHERE used_at IS NULL")
                .await
                .unwrap(),
            0
        );
    }

    /// Новая законная сессия общего web-аккаунта, выданная паролем в кабинете
    /// A, переживает перезапуск: прежние сессии отзываются только миграцией.
    #[tokio::test]
    async fn shared_web_login_survives_restart() {
        let app = testing::app("auth-shared-restart").await;
        let other = testing::second_tutor(&app).await;
        let web = app
            .state
            .db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        app.state
            .db
            .scoped(other)
            .add_student(web.student.user_id, "Маша", None)
            .await
            .unwrap();

        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let token = session_token(&headers);
        assert_eq!(stored_session_tutor(&app, &token).await, Some(TUTOR_ID));

        app.state.db.bootstrap_owner(TUTOR_ID).await.unwrap();

        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={token}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stored_session_tutor(&app, &token).await, Some(TUTOR_ID));
    }

    #[tokio::test]
    async fn telegram_link_rejections() {
        let app = testing::app("auth-tg-link-reject").await;

        // Репетитор и Telegram-ученик уже с Telegram id — 409.
        let tutor = tutor_session(&app).await;
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram/link",
            Some(&format!("session={tutor}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": ALREADY_LINKED })
        );

        testing::student(&app.state.db, 42, "Маша").await;
        assert_eq!(
            testing::call(
                &app.router,
                Method::POST,
                "/api/auth/telegram/link",
                Some(42),
                None,
            )
            .await,
            (StatusCode::CONFLICT, json!({ "error": ALREADY_LINKED }))
        );

        // Без входа — 401.
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram/link",
            None,
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Bot API недоступен: имя бота узнать нельзя, ссылку не выдать — 500.
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let cookie = format!("session={}", session_token(&headers));
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/telegram/link",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": "Внутренняя ошибка" })
        );
    }

    #[tokio::test]
    async fn password_login_student() {
        let app = testing::app("auth-password-student").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(web.login, "79991234567");
        assert_eq!(web.student.user_id, -1);

        let (status, headers, bytes) =
            post_password(&app.router, "+7 (999) 123-45-67", &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&token)
        );

        // Выданная cookie работает на существующих маршрутах ученика.
        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "student");
        assert_eq!(me["name"], "Маша");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/my",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            app.state
                .db
                .session_user(
                    &auth::session_hash(&token),
                    crate::service::now_utc(&app.state.config)
                )
                .await
                .unwrap(),
            Some(-1)
        );

        // Строка users не тронута: вход по паролю ничего не создаёт и не обновляет.
        let user = app.state.db.user_by_id(-1).await.unwrap().unwrap();
        assert_eq!(user.name, "Маша");
        assert_eq!(user.username, None);

        // Форма с ведущей `8` нормализуется в тот же логин: новая сессия.
        let (status, headers, bytes) =
            post_password(&app.router, "89991234567", &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        assert_ne!(session_token(&headers), token);
    }

    /// Пароль, выданный A, не открывает B после появления членства в B и выбора B;
    /// сброс и смена пароля закрепляют область A.
    #[tokio::test]
    async fn password_credential_never_opens_another_workspace() {
        let app = testing::app("auth-password-issuing").await;
        let other = testing::second_tutor(&app).await;
        let db = &app.state.db;
        let web = db
            .scoped(TUTOR_ID)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let user_id = web.student.user_id;
        let b_student = db
            .scoped(other)
            .add_student(user_id, "Маша", None)
            .await
            .unwrap();
        db.set_active_tutor(user_id, other).await.unwrap();

        // Старый пароль A выдаёт сессию A, хотя выбран B.
        let (status, headers, _) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let a_token = session_token(&headers);
        assert_eq!(
            stored_session_tutor(&app, &a_token).await,
            Some(TUTOR_ID)
        );

        // B не заменяет пароль A: отказ, хеш и владелец входа на месте.
        let before = db.web_password_hash(user_id).await.unwrap().unwrap();
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/students/{}/password", b_student.id),
            Some(other),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(body, json!({ "error": SHARED_PASSWORD }));
        assert_eq!(
            db.web_password_hash(user_id).await.unwrap(),
            Some(before)
        );
        let (_, _, pin) = db
            .web_account_by_login(&web.login)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pin, Some(TUTOR_ID));

        // A сбрасывает пароль: область остаётся A.
        let sid = web.student.id;
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/students/{sid}/password"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let reset = body["password"].as_str().unwrap().to_string();

        // Новый пароль всё ещё открывает A при выбранном B.
        db.set_active_tutor(user_id, other).await.unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &reset).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let token = session_token(&headers);
        assert_eq!(stored_session_tutor(&app, &token).await, Some(TUTOR_ID));

        // Смена пароля из сессии A не очищает и не расширяет область.
        let (status, headers, bytes) = testing::call_cookie(
            &app.router,
            Method::POST,
            "/api/auth/password/change",
            Some(&format!("session={token}")),
            Some("application/json"),
            json!({"current": reset, "new": "совсемновый"})
                .to_string()
                .into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let changed = session_token(&headers);
        let (_, _, pin) = db
            .web_account_by_login(&web.login)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pin, Some(TUTOR_ID));
        assert_eq!(
            stored_session_tutor(&app, &changed).await,
            Some(TUTOR_ID)
        );

        // Без активного членства в A пароль не откатывается к B.
        assert!(
            db.scoped(TUTOR_ID)
                .deactivate_student(user_id)
                .await
                .unwrap()
        );
        let (status, headers, body) =
            post_password(&app.router, &web.login, "совсемновый").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    /// Вход по паролю пишет кабинет, который выдал пароль.
    #[tokio::test]
    async fn password_login_uses_credential_tutor() {
        let app = testing::app("auth-password-picks-tutor").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) = post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            stored_session_tutor(&app, &session_token(&headers)).await,
            Some(TUTOR_ID)
        );
    }

    /// Настоящая база схемы до кабинетов: миграции владельцев и привязки
    /// пароля проходят до того, как bootstrap создаст первый кабинет.
    async fn pre_workspace_db(name: &str) -> (crate::db::Db, std::path::PathBuf) {
        use std::str::FromStr;

        let path = std::env::temp_dir().join(format!(
            "bot-test-pre-workspace-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations")
            .run_to(20261207000001, &pool)
            .await
            .unwrap();

        let now = chrono::Utc::now().trunc_subsecs(0);
        let hash = crate::web_account::hash_password("secret123").unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Тренер')",
            "INSERT INTO users (id, username, name) VALUES (-4, NULL, 'Веб')",
            "INSERT INTO students (id, user_id, name) VALUES (10, -4, 'Веб')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (-4, '79990000020', ?, ?)",
        )
        .bind(hash)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let db = crate::db::Db::connect(&url).await.unwrap();
        (db, path)
    }

    /// Прямая пересборка старой базы: пароль без привязки получает кабинет
    /// после bootstrap и открывает его; без этого шага вход остался бы закрыт.
    #[tokio::test]
    async fn password_login_after_pre_workspace_upgrade() {
        let (db, path) = pre_workspace_db("auth-pre-workspace").await;

        // Миграция привязки пароля уже прошла, но кабинета ещё не было.
        let (_, _, pin) = db
            .web_account_by_login("79990000020")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pin, None);

        db.bootstrap_owner(TUTOR_ID).await.unwrap();
        let (_, _, pin) = db
            .web_account_by_login("79990000020")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pin, Some(TUTOR_ID));

        let app = testing::app_on_db(
            db,
            path,
            testing::config(),
            false,
            url::Url::parse("http://127.0.0.1:9/").unwrap(),
        );
        let (status, headers, _) = post_password(&app.router, "79990000020", "secret123").await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let token = session_token(&headers);
        assert_eq!(stored_session_tutor(&app, &token).await, Some(TUTOR_ID));

        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(body["role"], "student");
        assert_eq!(body["login"], "79990000020");
    }

    /// Пароль не выдаёт cookie в кабинет, который выбрала только старая
    /// неоднозначная строка: активного членства там нет.
    #[tokio::test]
    async fn password_refuses_legacy_selection_without_membership() {
        let app = testing::app("auth-password-unserved").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        app.state
            .db
            .exec_test_sql(&format!(
                "DELETE FROM students WHERE user_id = {};
                 UPDATE users SET legacy_ambiguous = 1, active_tutor_id = {TUTOR_ID}
                 WHERE id = {}",
                web.student.user_id, web.student.user_id
            ))
            .await
            .unwrap();
        let (status, headers, bytes) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn password_login_rejections() {
        let app = testing::app("auth-password-bad").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();

        // Неизвестный логин, неверный пароль и ненормализуемый логин — один отказ.
        let bad_credentials = json!({ "error": BAD_CREDENTIALS });
        for (login, password) in [
            ("70000000000", "пароль"),
            (web.login.as_str(), "непароль"),
            ("abc", "пароль"),
            ("123", "пароль"),
            ("", "пароль"),
        ] {
            let (status, headers, bytes) = post_password(&app.router, login, password).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "логин {login:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                bad_credentials
            );
            assert!(headers.get("set-cookie").is_none());
        }

        // Неправильное тело — 400 до всякой проверки пароля.
        let bad_request = json!({ "error": BAD_REQUEST });
        let good = json!({ "login": web.login, "password": web.password });
        let cases: Vec<(Option<&str>, Vec<u8>)> = vec![
            (Some("application/json"), b"{".to_vec()),
            (Some("application/json"), Vec::new()),
            (Some("application/json"), json!({}).to_string().into_bytes()),
            (
                Some("application/json"),
                json!({ "login": 1, "password": "x" }).to_string().into_bytes(),
            ),
            (
                Some("application/json"),
                json!({ "login": "79991234567" }).to_string().into_bytes(),
            ),
            (Some("text/plain"), good.to_string().into_bytes()),
            (None, good.to_string().into_bytes()),
        ];
        for (content_type, body) in cases {
            let (status, headers, bytes) = testing::call_cookie(
                &app.router,
                Method::POST,
                "/api/auth/password",
                None,
                content_type,
                body,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                bad_request
            );
            assert!(headers.get("set-cookie").is_none());
        }
    }

    #[tokio::test]
    async fn password_login_deactivated() {
        let app = testing::app("auth-password-gone").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        assert!(
            app.state
                .db
                .deactivate_student(web.student.user_id)
                .await
                .unwrap()
        );

        // Верные данные деактивированного ученика — посторонний, без сессии.
        let (status, headers, bytes) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn password_login_parent() {
        let app = testing::app("auth-password-parent").await;
        let web = app
            .state
            .db
            .create_web_parent("Ольга", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(web.login, "79991234567");
        assert_eq!(web.parent.user_id, -1);

        let (status, headers, bytes) =
            post_password(&app.router, "+7 (999) 123-45-67", &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&token)
        );

        // Выданная cookie: роль parent, ученические маршруты закрыты.
        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "parent");
        assert_eq!(me["name"], "Ольга");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/my",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": auth::STUDENT_ONLY })
        );

        // Мягкое удаление: сессия отозвана.
        assert!(
            app.state
                .db
                .deactivate_parent(web.parent.user_id)
                .await
                .unwrap()
        );
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );

        // Парольный вход деактивированного родителя — посторонний, без сессии.
        let (status, headers, bytes) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    #[tokio::test]
    async fn deletion_revokes_browser_session() {
        let app = testing::app("auth-revoke-delete").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let token = session_token(&headers);

        let sid = app
            .state
            .db
            .student_by_user_id(-1)
            .await
            .unwrap()
            .unwrap()
            .id;
        let (status, _) = testing::call(
            &app.router,
            Method::DELETE,
            &format!("/api/students/{sid}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        // Старая cookie больше не работает.
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={token}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );
    }

    #[tokio::test]
    async fn password_reset_revokes_browser_session() {
        let app = testing::app("auth-revoke-reset").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let (status, headers, _) =
            post_password(&app.router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let token = session_token(&headers);

        let sid = app
            .state
            .db
            .student_by_user_id(-1)
            .await
            .unwrap()
            .unwrap()
            .id;
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            &format!("/api/students/{sid}/password"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let new_password = body["password"].as_str().unwrap().to_string();

        // Старая cookie отозвана, новый пароль работает.
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&format!("session={token}")),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NO_SESSION })
        );
        let (status, _, _) = post_password(&app.router, &web.login, &new_password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    #[tokio::test]
    async fn password_login_without_site_url() {
        let app = testing::app("auth-password-nosite").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        // Тот же state, но SITE_URL не задан: вход по паролю от него не зависит.
        let config = Arc::new(Config {
            site_url: None,
            ..testing::config()
        });
        let router = crate::web::router(crate::web::AppState {
            configs: Arc::new(Configs::new(config.clone())),
            config,
            db: app.state.db.clone(),
            bot: app.state.bot.clone(),
            registration_open: false,
        });

        let (status, headers, bytes) =
            post_password(&router, &web.login, &web.password).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let cookie = format!("session={}", session_token(&headers));
        let (status, _, bytes) = testing::call_cookie(
            &router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "student");
    }

    #[tokio::test]
    async fn link_login_student() {
        let app = testing::app("auth-link-student").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let link_token = web_login_token(&app, 42).await;

        let (status, headers, bytes) = post_link(&app.router, &link_token).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let token = session_token(&headers);
        assert_eq!(
            headers["set-cookie"].to_str().unwrap(),
            auth::session_cookie(&token)
        );

        // Выданная cookie работает на существующих маршрутах.
        let cookie = format!("session={token}");
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "student");
        assert_eq!(me["name"], "Маша");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/my",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // Прежняя ссылка без кабинета: сессия резолвится правилом 5 и пишется
        // в кабинет ученика.
        assert_eq!(stored_session_tutor(&app, &token).await, Some(TUTOR_ID));
        let now = crate::service::now_utc(&app.state.config);
        let viewer = app
            .state
            .db
            .session_viewer(&auth::session_hash(&token), now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(viewer.stored_tutor, Some(TUTOR_ID));
        assert_eq!(viewer.tutor, Some(TUTOR_ID));

        // Повторный обмен той же ссылки — отказ, без сессии.
        let (status, headers, bytes) = post_link(&app.router, &link_token).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": "Ссылка уже использована" })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    /// Ссылка, выданная кабинетом, открывает сессию в нём же.
    #[tokio::test]
    async fn link_login_reads_stored_tutor() {
        let app = testing::app("auth-link-stored-tutor").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&app.state.config);
        let link_token = invite::new_token();
        app.state
            .db
            .scoped(TUTOR_ID)
            .create_web_login(&link_token, 42, now, web_login::expires_at(now))
            .await
            .unwrap();

        let (status, headers, _) = post_link(&app.router, &link_token).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert_eq!(
            stored_session_tutor(&app, &session_token(&headers)).await,
            Some(TUTOR_ID)
        );
    }

    /// Связанная ссылка не открывает сессию, если членство в её кабинете убрали
    /// после выдачи ссылки; к другому кабинету она не откатывается.
    #[tokio::test]
    async fn link_refuses_bound_workspace_without_membership() {
        let app = testing::app("auth-link-member-removed").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&app.state.config);
        let link_token = invite::new_token();
        app.state
            .db
            .scoped(TUTOR_ID)
            .create_web_login(&link_token, 42, now, web_login::expires_at(now))
            .await
            .unwrap();
        // Членство убрали, но сама ссылка осталась: обмен должен отказать.
        app.state
            .db
            .exec_test_sql("UPDATE students SET active = 0 WHERE user_id = 42")
            .await
            .unwrap();

        let (status, headers, bytes) = post_link(&app.router, &link_token).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
        assert_eq!(
            app.state
                .db
                .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                .await
                .unwrap(),
            0
        );

        // Отказ откатил транзакцию: ссылка не использована и повтор даёт тот же
        // отказ, а не «уже использована».
        let used_at = app
            .state
            .db
            .scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM web_logins WHERE token_hash = '{}' AND used_at IS NOT NULL",
                auth::sha256_hex(&link_token)
            ))
            .await
            .unwrap();
        assert_eq!(used_at, 0);
        let (status, headers, bytes) = post_link(&app.router, &link_token).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": STRANGER })
        );
        assert!(headers.get("set-cookie").is_none());
    }

    /// Прежняя ссылка без кабинета тоже не выдаёт cookie, если правило 5
    /// выбрало кабинет только по старой неоднозначной строке.
    #[tokio::test]
    async fn link_refuses_legacy_selection_without_membership() {
        let app = testing::app("auth-link-unserved").await;
        legacy_selection_without_membership(&app, 42).await;
        let link_token = web_login_token(&app, 42).await;
        for _ in 0..2 {
            let (status, headers, bytes) = post_link(&app.router, &link_token).await;
            assert_eq!(status, StatusCode::FORBIDDEN);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": STRANGER })
            );
            assert!(headers.get("set-cookie").is_none());
            assert_eq!(
                app.state
                    .db
                    .scalar_test_sql("SELECT COUNT(*) FROM sessions")
                    .await
                    .unwrap(),
                0
            );
        }
        let used_at = app
            .state
            .db
            .scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM web_logins WHERE token_hash = '{}' AND used_at IS NOT NULL",
                auth::sha256_hex(&link_token)
            ))
            .await
            .unwrap();
        assert_eq!(used_at, 0);
    }

    #[tokio::test]
    async fn link_login_tutor() {
        let app = testing::app("auth-link-tutor").await;
        // issue_session требует строку users (внешний ключ sessions).
        app.state
            .db
            .upsert_user(&User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        let link_token = web_login_token(&app, TUTOR_ID).await;

        let (status, headers, bytes) = post_link(&app.router, &link_token).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        assert!(bytes.is_empty());
        let cookie = format!("session={}", session_token(&headers));
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/me",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let me = serde_json::from_slice::<Value>(&bytes).unwrap();
        assert_eq!(me["role"], "tutor");
        assert_eq!(me["name"], "Анна Петрова");
        let (status, _, _) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/students",
            Some(&cookie),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn link_rejections() {
        let app = testing::app("auth-link-bad").await;
        testing::student(&app.state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&app.state.config);

        // Неизвестный токен.
        let (status, headers, bytes) = post_link(&app.router, "no-such-token").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": "Ссылка не найдена" })
        );
        assert!(headers.get("set-cookie").is_none());

        // Просроченная ссылка: отказ не тратит её, повтор даёт тот же отказ.
        let expired = invite::new_token();
        app.state
            .db
            .create_web_login(
                &expired,
                42,
                now - chrono::TimeDelta::minutes(11),
                now - chrono::TimeDelta::minutes(1),
            )
            .await
            .unwrap();
        for _ in 0..2 {
            let (status, headers, bytes) = post_link(&app.router, &expired).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                json!({ "error": "Срок действия ссылки истёк" })
            );
            assert!(headers.get("set-cookie").is_none());
        }

        // Неправильное тело — 400 до всякой проверки ссылки.
        let bad_request = json!({ "error": BAD_REQUEST });
        let cases: Vec<(Option<&str>, Vec<u8>)> = vec![
            (Some("application/json"), b"{".to_vec()),
            (Some("application/json"), Vec::new()),
            (Some("application/json"), json!({}).to_string().into_bytes()),
            (
                Some("application/json"),
                json!({ "token": 1 }).to_string().into_bytes(),
            ),
            (
                Some("text/plain"),
                json!({ "token": "abc" }).to_string().into_bytes(),
            ),
        ];
        for (content_type, body) in cases {
            let (status, headers, bytes) = testing::call_cookie(
                &app.router,
                Method::POST,
                "/api/auth/link",
                None,
                content_type,
                body,
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(
                serde_json::from_slice::<Value>(&bytes).unwrap(),
                bad_request
            );
            assert!(headers.get("set-cookie").is_none());
        }
    }

    #[tokio::test]
    async fn link_and_info_disabled() {
        let app = testing::app("auth-link-off").await;
        // Тот же state, но SITE_URL не задан.
        let config = Arc::new(Config {
            site_url: None,
            ..testing::config()
        });
        let router = crate::web::router(crate::web::AppState {
            configs: Arc::new(Configs::new(config.clone())),
            config,
            db: app.state.db.clone(),
            bot: app.state.bot.clone(),
            registration_open: false,
        });
        testing::student(&app.state.db, 42, "Маша").await;
        let token = web_login_token(&app, 42).await;

        // Выключенный эндпоинт не тратит ссылку.
        let (status, headers, bytes) = post_link(&router, &token).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "error": NOT_FOUND })
        );
        assert!(headers.get("set-cookie").is_none());
        let (status, _, _) = post_link(&app.router, &token).await;
        assert_eq!(status, StatusCode::NO_CONTENT);

        let (status, _, bytes) = testing::call_cookie(
            &router,
            Method::GET,
            "/api/auth/info",
            None,
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "enabled": false, "bot_username": null })
        );
    }

    #[tokio::test]
    async fn login_routes_return_204_cookie_only() {
        let app = testing::app("auth-login-204").await;
        let web = app
            .state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        testing::student(&app.state.db, 43, "Петя").await;
        let link_token = web_login_token(&app, 43).await;

        async fn check_me(router: &axum::Router, token: &str) {
            let (status, _, bytes) = testing::call_cookie(
                router,
                Method::GET,
                "/api/me",
                Some(&format!("session={token}")),
                None,
                Vec::new(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let me = serde_json::from_slice::<Value>(&bytes).unwrap();
            assert!(me.get("role").is_some(), "{me}");
            assert!(me.get("token").is_none(), "{me}");
        }

        let assert_cookie_only = |status: StatusCode, headers: &axum::http::HeaderMap, bytes: &axum::body::Bytes| {
            assert_eq!(status, StatusCode::NO_CONTENT);
            assert!(bytes.is_empty());
            let token = session_token(headers);
            assert_eq!(
                headers["set-cookie"].to_str().unwrap(),
                auth::session_cookie(&token)
            );
            token
        };

        let now = chrono::Utc::now().timestamp().to_string();
        let tutor_id = TUTOR_ID.to_string();
        let widget = widget_body(
            &[
                ("auth_date", now.as_str()),
                ("first_name", testing::FIRST_NAME),
                ("id", tutor_id.as_str()),
            ],
            TOKEN,
        );
        let (status, headers, bytes) = post_widget(&app.router, &widget).await;
        let widget_token = assert_cookie_only(status, &headers, &bytes);
        check_me(&app.router, &widget_token).await;

        let (status, headers, bytes) = post_password(&app.router, &web.login, &web.password).await;
        let password_token = assert_cookie_only(status, &headers, &bytes);
        check_me(&app.router, &password_token).await;

        let (status, headers, bytes) = post_link(&app.router, &link_token).await;
        let link_token = assert_cookie_only(status, &headers, &bytes);
        check_me(&app.router, &link_token).await;

        let cookie = format!("session={password_token}");
        let (status, headers, bytes) =
            post_change(&app.router, &cookie, &web.password, "новыйпароль123").await;
        let changed_token = assert_cookie_only(status, &headers, &bytes);
        check_me(&app.router, &changed_token).await;
    }

    #[tokio::test]
    async fn info_enabled() {
        let app = testing::app_with_api("auth-info", testing::telegram_stub().await).await;
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/auth/info",
            None,
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "enabled": true, "bot_username": testing::BOT_USERNAME })
        );
    }

    #[tokio::test]
    async fn info_get_me_failure() {
        // Бот недоступен (127.0.0.1:9): имя бота — null, виджет всё равно работает.
        let app = testing::app("auth-info-bad").await;
        let (status, _, bytes) = testing::call_cookie(
            &app.router,
            Method::GET,
            "/api/auth/info",
            None,
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({ "enabled": true, "bot_username": null })
        );
    }
}