//! Вход в API: проверка подписи initData от Telegram и браузерной сессии, кабинет
//! и роль вызывающего.
use super::{AppState, error::ApiError};
use crate::{
    bot::role::Role,
    config::Config,
    db::Db,
    models::{Parent, Student},
};
use axum::{extract::FromRequestParts, http::request::Parts};
use chrono::{DateTime, SubsecRound, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use rand::distr::{Alphanumeric, SampleString};
use sha2::{Digest, Sha256};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

type HmacSha256 = Hmac<Sha256>;

/// Старше этого initData не принимается.
pub const MAX_AGE_SECS: i64 = 24 * 60 * 60;
/// Максимальный запас часов сервера для auth_date из Telegram.
pub const MAX_FUTURE_SKEW_SECS: i64 = 300;
pub const NO_AUTH: &str = "Откройте приложение из Telegram";
pub const BAD_AUTH: &str = "Подпись Telegram не сошлась. Откройте приложение заново";
pub const EXPIRED: &str = "Сессия устарела. Откройте приложение заново";
pub const STRANGER: &str = "Вы пока не записаны к репетитору";
pub const TUTOR_ONLY: &str = "Это доступно только репетитору";
pub const STUDENT_ONLY: &str = "Это доступно только ученикам";
pub const PARENT_ONLY: &str = "Это доступно только родителям";
pub const PARENT_READ_ONLY: &str = "Родителю доступно только чтение";
pub const RECEIPT_UPLOAD_ONLY: &str = "Чек загружает ученик или родитель";

/// Сколько дней живёт браузерная сессия; Max-Age cookie — 2592000 секунд.
pub const SESSION_DAYS: i64 = 30;
pub const NO_SESSION: &str = "Нужен вход в приложение";

#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct InitUser {
    pub id: i64,
    #[serde(default)]
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
}

impl InitUser {
    /// Так же, как `User::full_name` в teloxide.
    pub fn full_name(&self) -> String {
        match &self.last_name {
            Some(last) => format!("{} {last}", self.first_name),
            None => self.first_name.clone(),
        }
    }
}

/// HMAC строки проверки ключом `HMAC_SHA256("WebAppData", token)`.
pub(crate) fn mac(token: &str, data_check_string: &str) -> HmacSha256 {
    let mut key =
        HmacSha256::new_from_slice(b"WebAppData").expect("HMAC принимает ключ любой длины");
    key.update(token.as_bytes());
    let secret = key.finalize().into_bytes();
    let mut mac = HmacSha256::new_from_slice(&secret).expect("HMAC принимает ключ любой длины");
    mac.update(data_check_string.as_bytes());
    mac
}

/// HMAC строки проверки виджета ключом `SHA256(bot_token)` — не «WebAppData», как у initData.
pub(crate) fn mac_widget(token: &str, data_check_string: &str) -> HmacSha256 {
    let key = Sha256::digest(token.as_bytes());
    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC принимает ключ любой длины");
    mac.update(data_check_string.as_bytes());
    mac
}

/// Проверяет initData по правилам Telegram и возвращает пользователя.
pub fn validate(init_data: &str, token: &str, now: i64) -> Result<InitUser, &'static str> {
    let mut pairs: Vec<(String, String)> = url::form_urlencoded::parse(init_data.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let at = pairs
        .iter()
        .position(|(k, _)| k == "hash")
        .ok_or(BAD_AUTH)?;
    let (_, hash) = pairs.remove(at);
    if pairs.iter().any(|(k, _)| k == "hash") {
        return Err(BAD_AUTH);
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0));
    if pairs.windows(2).any(|w| w[0].0 == w[1].0) {
        return Err(BAD_AUTH);
    }
    let data_check_string = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tag = hex::decode(hash).map_err(|_| BAD_AUTH)?;
    mac(token, &data_check_string)
        .verify_slice(&tag)
        .map_err(|_| BAD_AUTH)?;
    let field = |name: &str| {
        pairs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let auth_date: i64 = field("auth_date")
        .and_then(|v| v.parse().ok())
        .ok_or(BAD_AUTH)?;
    if auth_date_expired(auth_date, now) {
        return Err(EXPIRED);
    }
    field("user")
        .and_then(|v| serde_json::from_str(v).ok())
        .ok_or(BAD_AUTH)
}

/// Поля Telegram Login Widget — тело `POST /api/auth/telegram`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct WidgetBody {
    pub id: i64,
    pub first_name: String,
    #[serde(default)]
    pub last_name: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub photo_url: Option<String>,
    pub auth_date: i64,
    pub hash: String,
}

fn auth_date_expired(auth_date: i64, now: i64) -> bool {
    now.saturating_sub(auth_date) > MAX_AGE_SECS
        || auth_date.saturating_sub(now) > MAX_FUTURE_SKEW_SECS
}

/// Проверенный вход через виджет: пользователь и хеш доказательства входа.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WidgetProof {
    pub user: InitUser,
    /// SHA-256 (lowercase hex) канонической подписанной строки виджета вместе с `hash`.
    pub proof_hash: String,
}

/// Проверяет виджет и возвращает пользователя вместе с хешем доказательства.
/// Та же проверка подписи/времени, что у `validate_widget`.
pub fn validate_widget_proof(
    body: &WidgetBody,
    token: &str,
    now: i64,
) -> Result<WidgetProof, &'static str> {
    let mut pairs: Vec<(&str, String)> = vec![
        ("auth_date", body.auth_date.to_string()),
        ("first_name", body.first_name.clone()),
        ("id", body.id.to_string()),
    ];
    if let Some(last) = &body.last_name {
        pairs.push(("last_name", last.clone()));
    }
    if let Some(username) = &body.username {
        pairs.push(("username", username.clone()));
    }
    if let Some(photo) = &body.photo_url {
        pairs.push(("photo_url", photo.clone()));
    }
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    let data_check_string = pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("\n");
    let tag = hex::decode(&body.hash).map_err(|_| BAD_AUTH)?;
    mac_widget(token, &data_check_string)
        .verify_slice(&tag)
        .map_err(|_| BAD_AUTH)?;
    if auth_date_expired(body.auth_date, now) {
        return Err(EXPIRED);
    }
    let canonical = format!("{data_check_string}\n{}", hex::encode(&tag));
    let proof_hash = sha256_hex(&canonical);
    Ok(WidgetProof {
        user: InitUser {
            id: body.id,
            first_name: body.first_name.clone(),
            last_name: body.last_name.clone(),
        },
        proof_hash,
    })
}

/// Проверяет поля Telegram Login Widget и возвращает пользователя.
/// Строка проверки: все поля кроме `hash` (необязательные — только если не null),
/// сортировка по ключу, `key=value` через `\n`; ключ — SHA256(bot_token).
pub fn validate_widget(body: &WidgetBody, token: &str, now: i64) -> Result<InitUser, &'static str> {
    validate_widget_proof(body, token, now).map(|proof| proof.user)
}

/// Случайный токен сессии: 32 символа латиницы и цифр, как `invite::new_token`.
pub fn new_session_token() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), 32)
}

/// SHA-256 в lowercase hex: единое хранилище токенов (сессии, ссылки, приглашения, повтор виджета).
pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// В базе лежит только SHA-256 токена: lowercase hex, 64 символа.
pub fn session_hash(token: &str) -> String {
    sha256_hex(token)
}

/// Полный заголовок Set-Cookie для входа (30 дней).
pub fn session_cookie(token: &str) -> String {
    format!("session={token}; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000")
}

/// Полный заголовок Set-Cookie для выхода.
pub fn clear_session_cookie() -> String {
    "session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0".to_string()
}

/// Создаёт сессию на 30 дней и возвращает СЫРОЙ токен: cookie строит маршрут.
/// Доли секунды срезаются: база сравнивает время как текст (`Config::now`).
/// Только для тестов.
#[cfg(test)]
pub async fn issue_session(db: &Db, user_id: i64, now: DateTime<Utc>) -> anyhow::Result<String> {
    let now = now.trunc_subsecs(0);
    let token = new_session_token();
    db.create_session(user_id, &session_hash(&token), now, now + TimeDelta::days(SESSION_DAYS))
        .await?;
    Ok(token)
}

/// Первое непустое значение cookie `session` из заголовков запроса.
pub(crate) fn cookie_session(headers: &axum::http::HeaderMap) -> Option<String> {
    for value in headers.get_all(axum::http::header::COOKIE) {
        let Ok(value) = value.to_str() else { continue };
        for pair in value.split(';') {
            if let Some(token) = pair.trim().strip_prefix("session=") {
                if !token.is_empty() {
                    return Some(token.to_string());
                }
            }
        }
    }
    None
}

/// Токен сессии из заголовка `Authorization: Bearer …`; пустой токен игнорируется,
/// как пустая cookie `session=`.
pub(crate) fn bearer_session(headers: &axum::http::HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .map(str::to_string)
}

/// IP клиента для ограничения частоты входа: заголовки прокси читаются только
/// от доверенного адреса соединения.
pub struct ClientIp(pub String);

static UNTRUSTED_FORWARDED_HEADERS_WARNED: AtomicBool = AtomicBool::new(false);

impl FromRequestParts<AppState> for ClientIp {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
            .map(|connect| connect.0);
        if let Some(addr) = peer {
            let trusted = &state.config.trusted_proxies;
            let has_forwarding_header = parts.headers.contains_key("x-forwarded-for")
                || parts.headers.contains_key("cf-connecting-ip");
            if has_forwarding_header
                && !crate::login_throttle::is_trusted_proxy(addr.ip(), trusted)
                && !UNTRUSTED_FORWARDED_HEADERS_WARNED.swap(true, Ordering::Relaxed)
            {
                log::warn!(
                    "Заголовки прокси получены от недоверенного адреса соединения; \
                     используется адрес соединения"
                );
            }
        }
        Ok(ClientIp(crate::login_throttle::client_ip(
            &parts.headers,
            peer,
            &state.config.trusted_proxies,
        )))
    }
}

/// Стабильное доказательство браузерной сессии заявки: хеш токена, по которому
/// её можно перепроверить. Синтетический отрицательный `users.id` освобождается
/// после привязки Telegram и может достаться другому аккаунту, поэтому маршруты,
/// которые пишут от имени сессии после внешнего ожидания, обязаны заново сверить
/// эту строку в своей транзакции, а не доверять снимку экстрактора.
#[derive(Clone)]
pub struct SessionProof {
    pub token_hash: String,
}

/// Прошедший проверку вызывающий и кабинет, который его обслуживает. Живёт в
/// `parts.extensions`: второй экстрактор той же заявки берёт готовое значение.
/// Публичный, потому что `routes::me` принимает его параметром обработчика.
#[derive(Clone)]
pub struct Viewer {
    pub user: InitUser,
    /// `None` — кабинета нет (посторонний или приостановленный репетитор).
    pub tutor: Option<i64>,
    /// Конфиг кабинета; без кабинета — базовый конфиг `AppState` (как `AppContext::stranger`).
    pub config: Arc<Config>,
    /// Дескриптор кабинета; без кабинета — общий дескриптор `AppState`.
    pub db: Db,
    pub role: Role,
    /// `true` — личность подтверждена подписью initData (`tma`), `false` —
    /// браузерной сессией. Только подписи Telegram можно предложить регистрацию:
    /// регистрация на сайте вне области работ.
    pub signed_init_data: bool,
}

impl FromRequestParts<AppState> for Viewer {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        viewer_of(parts, state).await
    }
}

/// Кабинет, который обслуживает заявку. Единственное значение, из которого
/// экстракторы строят вызывающего; `Role::Stranger` сюда не попадает.
#[derive(Clone)]
pub struct Tenant {
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
    pub user: InitUser,
    pub role: Role,
}

/// Чем вызывающий доказал личность: проверенной подписью Telegram или
/// браузерной сессией. Роль сюда не входит: `Tutor` её не читает.
enum Credential {
    Telegram(InitUser),
    Session(String),
}

/// Проверка подписи и приоритет заголовков (`tma` важнее Bearer, Bearer —
/// cookie), общие для всех экстракторов. Роль не читается.
async fn credential(parts: &Parts, state: &AppState) -> Result<Credential, ApiError> {
    if let Some(data) = parts
        .headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("tma "))
    {
        let user = validate(data, state.bot.token(), chrono::Utc::now().timestamp())
            .map_err(ApiError::Unauthorized)?;
        return Ok(Credential::Telegram(user));
    }
    // Непустой Bearer важнее cookie, но уступает tma; к cookie не откатывается.
    let Some(token) = bearer_session(&parts.headers).or_else(|| cookie_session(&parts.headers))
    else {
        // Без cookie — как раньше; cookie есть, но сессии в нём нет — «нужен вход».
        let text = if parts.headers.contains_key(axum::http::header::COOKIE) {
            NO_SESSION
        } else {
            NO_AUTH
        };
        return Err(ApiError::Unauthorized(text));
    };
    Ok(Credential::Session(token))
}

/// Проверяет credential и резолвит ровно один кабинет на заявку; значение
/// запоминается в `parts.extensions`, поэтому два экстрактора одной заявки не
/// прочитают два разных кабинета. Ничего не пишет: кабинет выводится правилом 5.
pub(crate) async fn viewer_of(parts: &mut Parts, state: &AppState) -> Result<Viewer, ApiError> {
    if let Some(viewer) = parts.extensions.get::<Viewer>() {
        return Ok(viewer.clone());
    }
    let viewer = match credential(parts, state).await? {
        Credential::Telegram(user) => {
            let Some(tutor) = state.db.active_tutor(user.id).await? else {
                return Ok(no_tutor(parts, state, user, true));
            };
            let db = state.db.scoped(tutor);
            let config = state.configs.get(&db).await?;
            // Записи роли — только из выбранного кабинета: ученик другого
            // кабинета не даёт здесь роли ученика.
            let (student, parent) = db.role_records(user.id).await?;
            let role = Role::from_records(&config, user.id, student, parent);
            // Кабинет без роли прав не даёт: та же ветка, что у `AppContext::resolve`.
            if matches!(role, Role::Stranger) {
                return Ok(no_tutor(parts, state, user, true));
            }
            Viewer { user, tutor: Some(tutor), config, db, role, signed_init_data: true }
        }
        Credential::Session(token) => {
            let token_hash = session_hash(&token);
            let now = Utc::now().trunc_subsecs(0);
            let Some(snapshot) = state.db.session_viewer(&token_hash, now).await? else {
                return Err(ApiError::Unauthorized(NO_SESSION));
            };
            // Доказательство живёт рядом с разрешённым кабинетом: запись от имени
            // сессии перепроверит его в своей транзакции.
            parts.extensions.insert(SessionProof { token_hash });
            let user = InitUser {
                id: snapshot.user.id,
                first_name: snapshot.user.name,
                last_name: None,
            };
            // Сессию с сохранённым и уже не обслуживаемым кабинетом отзываем:
            // откат к другому кабинету запрещён.
            if snapshot.stored_tutor.is_some() && snapshot.tutor.is_none() {
                return Err(ApiError::Unauthorized(NO_SESSION));
            }
            let Some(tutor) = snapshot.tutor else {
                return Ok(no_tutor(parts, state, user, false));
            };
            let db = state.db.scoped(tutor);
            let config = state.configs.get(&db).await?;
            let role =
                Role::from_records(&config, snapshot.user.id, snapshot.student, snapshot.parent);
            // Обслуживаемый кабинет всегда даёт роль; иначе закрываемся.
            if matches!(role, Role::Stranger) {
                return Err(ApiError::Unauthorized(NO_SESSION));
            }
            Viewer { user, tutor: Some(tutor), config, db, role, signed_init_data: false }
        }
    };
    parts.extensions.insert(viewer.clone());
    Ok(viewer)
}

/// Сегодняшний путь постороннего: базовые конфиг и база, `Role::Stranger`.
/// Значение тоже живёт в `parts.extensions`; `Tenant` из него не строится.
fn no_tutor(
    parts: &mut Parts,
    state: &AppState,
    user: InitUser,
    signed_init_data: bool,
) -> Viewer {
    let viewer = Viewer {
        user,
        tutor: None,
        config: state.config.clone(),
        db: state.db.clone(),
        role: Role::Stranger,
        signed_init_data,
    };
    parts.extensions.insert(viewer.clone());
    viewer
}

/// Личность, доказанная credential, без разрешения кабинета и чтения его
/// настроек. Нужна регистрации: она обслуживает и пользователя без кабинета, и
/// повтор уже созданного, у которого строка `app_settings` может быть нечитаема.
pub struct SignupUser {
    pub user: InitUser,
    pub signed_init_data: bool,
}

impl FromRequestParts<AppState> for SignupUser {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        match credential(parts, state).await? {
            Credential::Telegram(user) => {
                Ok(SignupUser { user, signed_init_data: true })
            }
            Credential::Session(token) => {
                let token_hash = session_hash(&token);
                let now = Utc::now().trunc_subsecs(0);
                let Some(snapshot) = state.db.session_viewer(&token_hash, now).await? else {
                    return Err(ApiError::Unauthorized(NO_SESSION));
                };
                // Как у `Viewer`: сессию с сохранённым и уже не обслуживаемым
                // кабинетом отзываем, не откатываясь к другому.
                if snapshot.stored_tutor.is_some() && snapshot.tutor.is_none() {
                    return Err(ApiError::Unauthorized(NO_SESSION));
                }
                Ok(SignupUser {
                    user: InitUser {
                        id: snapshot.user.id,
                        first_name: snapshot.user.name,
                        last_name: None,
                    },
                    signed_init_data: false,
                })
            }
        }
    }
}

/// Единственное место, где `Viewer` становится `Tenant`.
pub(crate) async fn tenant_opt(
    parts: &mut Parts,
    state: &AppState,
) -> Result<Option<Tenant>, ApiError> {
    let viewer = viewer_of(parts, state).await?;
    let Some(tutor) = viewer.tutor else {
        return Ok(None);
    };
    Ok(Some(Tenant {
        tutor,
        config: viewer.config,
        db: viewer.db,
        user: viewer.user,
        role: viewer.role,
    }))
}

/// Кабинет вызывающего; без кабинета — `403 STRANGER`.
pub(crate) async fn tenant_of(parts: &mut Parts, state: &AppState) -> Result<Tenant, ApiError> {
    tenant_opt(parts, state)
        .await?
        .ok_or(ApiError::Forbidden(STRANGER))
}

/// Любой допустимый вызывающий: репетитор, активный ученик или активный родитель.
/// Несёт тот же кабинет, что `Tutor`, чтобы обработчики смешанных ролей не читали
/// `AppState.db`/`AppState.config`.
pub struct Caller {
    pub user: InitUser,
    /// Никогда не `Role::Stranger`.
    pub role: Role,
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
    /// `Some` — заявка пришла с браузерной сессией, и запись может потребовать
    /// перепроверить её строку; `None` — доказана подписью Telegram.
    pub session: Option<SessionProof>,
}

impl FromRequestParts<AppState> for Caller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(tenant) = tenant_opt(parts, state).await? else {
            return Err(ApiError::Forbidden(STRANGER));
        };
        Ok(Caller {
            user: tenant.user,
            role: tenant.role,
            tutor: tenant.tutor,
            config: tenant.config,
            db: tenant.db,
            session: parts.extensions.get::<SessionProof>().cloned(),
        })
    }
}

/// Только репетитор; несёт уже разрешённые дескриптор и снимок кабинета.
/// Второй раз кабинет не резолвить: `tenant_opt` сделал это один раз на заявку.
pub struct Tutor {
    pub user: InitUser,
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
}

impl FromRequestParts<AppState> for Tutor {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(tenant) = tenant_opt(parts, state).await? else {
            return Err(ApiError::Forbidden(TUTOR_ONLY));
        };
        // `is_admin` теперь означает «репетитор этого кабинета».
        if !tenant.config.is_admin(tenant.user.id) {
            return Err(ApiError::Forbidden(TUTOR_ONLY));
        }
        Ok(Tutor { user: tenant.user, tutor: tenant.tutor, config: tenant.config, db: tenant.db })
    }
}

/// Только активный ученик; несёт уже разрешённый кабинет, чтобы обработчики
/// не читали `AppState.db`/`AppState.config`.
pub struct StudentCaller {
    pub student: Student,
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
}

impl FromRequestParts<AppState> for StudentCaller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(tenant) = tenant_opt(parts, state).await? else {
            return Err(ApiError::Forbidden(STRANGER));
        };
        match tenant.role {
            Role::Student(student) => Ok(StudentCaller {
                student,
                tutor: tenant.tutor,
                config: tenant.config,
                db: tenant.db,
            }),
            Role::Tutor | Role::Parent(_) => Err(ApiError::Forbidden(STUDENT_ONLY)),
            Role::Stranger => unreachable!("Tenant не пропускает посторонних"),
        }
    }
}

/// Только активный родитель; несёт уже разрешённый кабинет, чтобы обработчики
/// не читали `AppState.db`/`AppState.config`.
pub struct ParentCaller {
    pub parent: Parent,
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
}

impl FromRequestParts<AppState> for ParentCaller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(tenant) = tenant_opt(parts, state).await? else {
            return Err(ApiError::Forbidden(STRANGER));
        };
        match tenant.role {
            Role::Parent(parent) => Ok(ParentCaller {
                parent,
                tutor: tenant.tutor,
                config: tenant.config,
                db: tenant.db,
            }),
            Role::Tutor | Role::Student(_) => Err(ApiError::Forbidden(PARENT_ONLY)),
            Role::Stranger => unreachable!("Tenant не пропускает посторонних"),
        }
    }
}

/// Загрузка чека: только активный ученик или активный родитель (item 7).
/// Репетитор и посторонний — 403 RECEIPT_UPLOAD_ONLY (у чека свой отказ, не
/// TUTOR_ONLY/STRANGER); без подписи — 401. Роль проверяется на каждый запрос.
/// Несёт уже разрешённый кабинет, чтобы обработчики не читали
/// `AppState.db`/`AppState.config`.
pub struct ReceiptCaller {
    pub role: Role,
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
}

impl FromRequestParts<AppState> for ReceiptCaller {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let Some(tenant) = tenant_opt(parts, state).await? else {
            return Err(ApiError::Forbidden(RECEIPT_UPLOAD_ONLY));
        };
        if matches!(tenant.role, Role::Student(_) | Role::Parent(_)) {
            Ok(ReceiptCaller {
                role: tenant.role,
                tutor: tenant.tutor,
                config: tenant.config,
                db: tenant.db,
            })
        } else {
            Err(ApiError::Forbidden(RECEIPT_UPLOAD_ONLY))
        }
    }
}

impl FromRequestParts<AppState> for Tenant {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        tenant_of(parts, state).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing::{self, TOKEN, TUTOR_ID};
    use axum::{
        Json, Router,
        body::Body,
        http::{Method, Request, StatusCode},
        routing::get,
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    const VECTOR_TOKEN: &str = "5768337691:AAH5YkoiEuPk8-FZa32hStHTqXiLPtAEhx8";
    const VECTOR: &str = "query_id=AAHdF6IQAAAAAN0XohDhrOrc&user=%7B%22id%22%3A279058397%2C%22first_name%22%3A%22Vladislav%22%2C%22last_name%22%3A%22Kibenko%22%2C%22username%22%3A%22vdkfrost%22%2C%22language_code%22%3A%22ru%22%2C%22is_premium%22%3Atrue%7D&auth_date=1662771648&hash=c501b71e775f74ce10e377dea85a7ea24ecd640b223ea86dfe453e0eaed2e2b2";
    const VECTOR_DATE: i64 = 1662771648;

    #[test]
    fn known_vector() {
        let user = validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE + 60).unwrap();
        assert_eq!(user.id, 279058397);
        assert_eq!(user.full_name(), "Vladislav Kibenko");
    }

    #[test]
    fn known_vector_tampered() {
        let tampered = VECTOR.replace("auth_date=1662771648", "auth_date=1662771649");
        assert_eq!(
            validate(&tampered, VECTOR_TOKEN, VECTOR_DATE + 60),
            Err(BAD_AUTH)
        );
        assert_eq!(validate(VECTOR, "0:other", VECTOR_DATE + 60), Err(BAD_AUTH));
    }

    #[test]
    fn expiry() {
        assert!(validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE + MAX_AGE_SECS).is_ok());
        assert_eq!(
            validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE + MAX_AGE_SECS + 1),
            Err(EXPIRED)
        );
    }

    #[test]
    fn future_skew_boundaries() {
        assert!(validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE - MAX_FUTURE_SKEW_SECS).is_ok());
        assert_eq!(
            validate(VECTOR, VECTOR_TOKEN, VECTOR_DATE - MAX_FUTURE_SKEW_SECS - 1),
            Err(EXPIRED)
        );
        let body = WidgetBody {
            id: 5,
            first_name: "Аня".into(),
            last_name: None,
            username: None,
            photo_url: None,
            auth_date: 1000,
            hash: testing::sign_widget(
                &[("auth_date", "1000"), ("first_name", "Аня"), ("id", "5")],
                TOKEN,
            ),
        };
        assert!(validate_widget(&body, TOKEN, 1000 - MAX_FUTURE_SKEW_SECS).is_ok());
        assert_eq!(
            validate_widget(&body, TOKEN, 1000 - MAX_FUTURE_SKEW_SECS - 1),
            Err(EXPIRED)
        );
    }

    #[test]
    fn signature_field_is_signed() {
        let user = json!({"id": 5, "first_name": "Аня"}).to_string();
        let signed = testing::sign(
            &[("auth_date", "1000"), ("signature", "abc"), ("user", &user)],
            TOKEN,
        );
        assert!(validate(&signed, TOKEN, 1000).is_ok());
        let stripped = signed.replace("signature=abc&", "");
        assert_ne!(stripped, signed);
        assert_eq!(validate(&stripped, TOKEN, 1000), Err(BAD_AUTH));
    }

    #[test]
    fn malformed() {
        let user = json!({"id": 5, "first_name": "Аня"}).to_string();
        let good = testing::sign(&[("auth_date", "1000"), ("user", &user)], TOKEN);
        assert!(validate(&good, TOKEN, 1000).is_ok());
        let no_hash = good.split("&hash=").next().unwrap().to_string();
        let double = format!("{good}&hash=00");
        let no_user = testing::sign(&[("auth_date", "1000")], TOKEN);
        let no_date = testing::sign(&[("user", &user)], TOKEN);
        let bad_date = testing::sign(&[("auth_date", "x"), ("user", &user)], TOKEN);
        for data in [
            "",
            "hash=zz",
            no_hash.as_str(),
            double.as_str(),
            no_user.as_str(),
            no_date.as_str(),
            bad_date.as_str(),
        ] {
            assert_eq!(validate(data, TOKEN, 1000), Err(BAD_AUTH), "{data}");
        }
    }

    #[test]
    fn widget_known_vector() {
        // Хеши посчитаны независимо (Python hashlib/hmac, ключ SHA256(TOKEN)),
        // не функциями этого модуля: защита от круговой самоподписи.
        let body = WidgetBody {
            id: 279058397,
            first_name: "Vladislav".into(),
            last_name: Some("Kibenko".into()),
            username: Some("vdkfrost".into()),
            photo_url: None,
            auth_date: 1662771648,
            hash: "e1b4d75bea06baf4833a381041613ac6b317c5fbc7ce9479c2f5acb480460e5d".into(),
        };
        let user = validate_widget(&body, TOKEN, 1662771648 + 60).unwrap();
        assert_eq!(user.id, 279058397);
        assert_eq!(user.full_name(), "Vladislav Kibenko");
        assert_eq!(
            testing::sign_widget(
                &[
                    ("auth_date", "1662771648"),
                    ("first_name", "Vladislav"),
                    ("id", "279058397"),
                    ("last_name", "Kibenko"),
                    ("username", "vdkfrost"),
                ],
                TOKEN,
            ),
            body.hash
        );
        // Минимальный набор: только обязательные поля, второй независимый вектор.
        let minimal = WidgetBody {
            id: 279058397,
            first_name: "Vladislav".into(),
            last_name: None,
            username: None,
            photo_url: None,
            auth_date: 1662771648,
            hash: "16ff0d2cfc0d21767c86632ea431f3f772d381318eb3fd41c01cef3939f69132".into(),
        };
        let user = validate_widget(&minimal, TOKEN, 1662771648 + 60).unwrap();
        assert_eq!(user.full_name(), "Vladislav");
        assert_eq!(
            testing::sign_widget(
                &[("auth_date", "1662771648"), ("first_name", "Vladislav"), ("id", "279058397")],
                TOKEN,
            ),
            minimal.hash
        );
    }

    #[test]
    fn widget_tampered() {
        let body = WidgetBody {
            id: 5,
            first_name: "Аня".into(),
            last_name: None,
            username: None,
            photo_url: None,
            auth_date: 1000,
            hash: testing::sign_widget(
                &[("auth_date", "1000"), ("first_name", "Аня"), ("id", "5")],
                TOKEN,
            ),
        };
        assert!(validate_widget(&body, TOKEN, 1000).is_ok());
        // Поле изменили после подписи.
        assert_eq!(
            validate_widget(
                &WidgetBody { first_name: "Другая".into(), ..body.clone() },
                TOKEN,
                1000
            ),
            Err(BAD_AUTH)
        );
        // Чужой токен бота.
        assert_eq!(validate_widget(&body, "0:other", 1000), Err(BAD_AUTH));
        // Хеш не в hex.
        assert_eq!(
            validate_widget(&WidgetBody { hash: "zz".into(), ..body.clone() }, TOKEN, 1000),
            Err(BAD_AUTH)
        );
        // Подпись ключом initData («WebAppData») виджету не подходит.
        let initdata_hash = hex::encode(
            hmac::Mac::finalize(mac(TOKEN, "auth_date=1000\nfirst_name=Аня\nid=5")).into_bytes(),
        );
        assert_eq!(
            validate_widget(&WidgetBody { hash: initdata_hash, ..body.clone() }, TOKEN, 1000),
            Err(BAD_AUTH)
        );
        // Поле присутствует, но не было подписано.
        assert_eq!(
            validate_widget(
                &WidgetBody {
                    photo_url: Some("https://example.ru/p.jpg".into()),
                    ..body.clone()
                },
                TOKEN,
                1000
            ),
            Err(BAD_AUTH)
        );
    }

    #[test]
    fn widget_expiry() {
        let body = WidgetBody {
            id: 5,
            first_name: "Аня".into(),
            last_name: None,
            username: None,
            photo_url: None,
            auth_date: 1000,
            hash: testing::sign_widget(
                &[("auth_date", "1000"), ("first_name", "Аня"), ("id", "5")],
                TOKEN,
            ),
        };
        assert!(validate_widget(&body, TOKEN, 1000 + MAX_AGE_SECS).is_ok());
        assert_eq!(
            validate_widget(&body, TOKEN, 1000 + MAX_AGE_SECS + 1),
            Err(EXPIRED)
        );
    }

    #[test]
    fn widget_optional_fields() {
        // Пустая строка — присутствующее поле: входит в строку проверки как `last_name=`.
        let body = WidgetBody {
            id: 5,
            first_name: "Аня".into(),
            last_name: Some("".into()),
            username: None,
            photo_url: None,
            auth_date: 1000,
            hash: testing::sign_widget(
                &[
                    ("auth_date", "1000"),
                    ("first_name", "Аня"),
                    ("id", "5"),
                    ("last_name", ""),
                ],
                TOKEN,
            ),
        };
        assert!(validate_widget(&body, TOKEN, 1000).is_ok());
        // Хеш без `last_name` для тела с пустым `last_name` не сходится.
        let three = testing::sign_widget(
            &[("auth_date", "1000"), ("first_name", "Аня"), ("id", "5")],
            TOKEN,
        );
        assert_eq!(
            validate_widget(&WidgetBody { hash: three.clone(), ..body.clone() }, TOKEN, 1000),
            Err(BAD_AUTH)
        );
        // Явные null в JSON — как отсутствующие поля.
        let nulls: WidgetBody = serde_json::from_value(json!({
            "id": 5,
            "first_name": "Аня",
            "auth_date": 1000,
            "last_name": null,
            "username": null,
            "photo_url": null,
            "hash": three,
        }))
        .unwrap();
        assert_eq!(nulls.last_name, None);
        assert_eq!(nulls.username, None);
        assert_eq!(nulls.photo_url, None);
        assert!(validate_widget(&nulls, TOKEN, 1000).is_ok());
    }

    #[test]
    fn widget_proof_is_canonical() {
        let signed = |fields: &[(&str, &str)]| {
            let get = |key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
            WidgetBody {
                id: get("id").unwrap().parse().unwrap(),
                first_name: get("first_name").unwrap().into(),
                last_name: get("last_name").map(str::to_string),
                username: get("username").map(str::to_string),
                photo_url: get("photo_url").map(str::to_string),
                auth_date: get("auth_date").unwrap().parse().unwrap(),
                hash: testing::sign_widget(fields, TOKEN),
            }
        };
        let base_fields = [("auth_date", "1000"), ("first_name", "Аня"), ("id", "5")];
        let base = signed(&base_fields);
        let proof = validate_widget_proof(&base, TOKEN, 1000).unwrap();
        assert_eq!(
            proof.proof_hash,
            "67d1fb4e74c93f472d5eeb05dadcd8bafc1e3437b6ff998add54d9a9c0502842"
        );
        assert_eq!(proof.proof_hash.len(), 64);
        assert!(
            proof
                .proof_hash
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        );

        // Регистр hex-подписи не меняет доказательство.
        let upper = WidgetBody { hash: base.hash.to_uppercase(), ..base.clone() };
        assert_eq!(validate_widget_proof(&upper, TOKEN, 1000).unwrap(), proof);

        // Явные null необязательных полей — как отсутствующие.
        let nulls: WidgetBody = serde_json::from_value(json!({
            "id": 5,
            "first_name": "Аня",
            "auth_date": 1000,
            "last_name": null,
            "username": null,
            "photo_url": null,
            "hash": base.hash,
        }))
        .unwrap();
        assert_eq!(validate_widget_proof(&nulls, TOKEN, 1000).unwrap(), proof);

        // Изменение любого подписанного поля меняет доказательство.
        for fields in [
            vec![("auth_date", "1001"), ("first_name", "Аня"), ("id", "5")],
            vec![("auth_date", "1000"), ("first_name", "Другая"), ("id", "5")],
            vec![("auth_date", "1000"), ("first_name", "Аня"), ("id", "6")],
            vec![
                ("auth_date", "1000"),
                ("first_name", "Аня"),
                ("id", "5"),
                ("last_name", "Петрова"),
            ],
            vec![
                ("auth_date", "1000"),
                ("first_name", "Аня"),
                ("id", "5"),
                ("username", "anna"),
            ],
            vec![
                ("auth_date", "1000"),
                ("first_name", "Аня"),
                ("id", "5"),
                ("photo_url", "https://example.ru/p.jpg"),
            ],
        ] {
            let changed = signed(&fields);
            let changed = validate_widget_proof(&changed, TOKEN, 1000).unwrap();
            assert_ne!(changed.proof_hash, proof.proof_hash, "{fields:?}");
        }
    }

    #[tokio::test]
    async fn extractors() {
        let test_app = testing::app("auth-extractors").await;
        let state = &test_app.state;
        state
            .db
            .upsert_user(&crate::models::User {
                id: 42,
                username: None,
                name: "Маша".into(),
            })
            .await
            .unwrap();
        state.db.add_student(42, "Маша", None).await.unwrap();
        testing::parent(&state.db, 44, "Ольга").await;
        let router = Router::new()
            .route(
                "/t",
                get(|t: Tutor| async move { Json(json!({"id": t.user.id})) }),
            )
            .route(
                "/s",
                get(|s: StudentCaller| async move { Json(json!({"id": s.student.user_id})) }),
            )
            .route(
                "/p",
                get(|p: ParentCaller| async move { Json(json!({"id": p.parent.user_id})) }),
            )
            .with_state(state.clone());
        let err = |text: &str| json!({ "error": text });

        let (status, body) = testing::call(&router, Method::GET, "/t", Some(TUTOR_ID), None).await;
        assert_eq!((status.as_u16(), body), (200, json!({"id": TUTOR_ID})));
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(TUTOR_ID), None).await;
        assert_eq!((status.as_u16(), body), (403, err(STUDENT_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(42), None).await;
        assert_eq!((status.as_u16(), body), (200, json!({"id": 42})));
        let (status, body) = testing::call(&router, Method::GET, "/t", Some(42), None).await;
        assert_eq!((status.as_u16(), body), (403, err(TUTOR_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(777), None).await;
        assert_eq!((status.as_u16(), body), (403, err(STRANGER)));
        let (status, body) = testing::call(&router, Method::GET, "/t", None, None).await;
        assert_eq!((status.as_u16(), body), (401, err(NO_AUTH)));
        let (status, body) = testing::call(&router, Method::GET, "/p", Some(44), None).await;
        assert_eq!((status.as_u16(), body), (200, json!({"id": 44})));
        let (status, body) = testing::call(&router, Method::GET, "/p", Some(TUTOR_ID), None).await;
        assert_eq!((status.as_u16(), body), (403, err(PARENT_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/p", Some(42), None).await;
        assert_eq!((status.as_u16(), body), (403, err(PARENT_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/p", Some(777), None).await;
        assert_eq!((status.as_u16(), body), (403, err(STRANGER)));
        // Родитель не ученик и не репетитор.
        let (status, body) = testing::call(&router, Method::GET, "/s", Some(44), None).await;
        assert_eq!((status.as_u16(), body), (403, err(STUDENT_ONLY)));
        let (status, body) = testing::call(&router, Method::GET, "/t", Some(44), None).await;
        assert_eq!((status.as_u16(), body), (403, err(TUTOR_ONLY)));
    }

    #[test]
    fn session_token_and_hash() {
        let a = new_session_token();
        let b = new_session_token();
        assert_ne!(a, b);
        for token in [&a, &b] {
            assert_eq!(token.len(), 32);
            assert!(token.chars().all(|c| c.is_ascii_alphanumeric()));
        }
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(session_hash("abc"), sha256_hex("abc"));
        assert_eq!(session_hash(&a), sha256_hex(&a));
        assert_eq!(session_hash(&a).len(), 64);
    }

    #[test]
    fn cookie_strings() {
        assert_eq!(
            session_cookie("Tok123"),
            "session=Tok123; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=2592000"
        );
        assert_eq!(
            clear_session_cookie(),
            "session=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0"
        );
    }

    #[tokio::test]
    async fn cookie_login_roles() {
        let app = testing::app("auth-cookie-roles").await;
        let state = &app.state;
        // Внешние ключи включены: строка пользователя нужна и репетитору.
        state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        testing::student(&state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&state.config);
        let tutor_token = issue_session(&state.db, TUTOR_ID, now).await.unwrap();
        let student_token = issue_session(&state.db, 42, now).await.unwrap();
        async fn get(
            router: &Router,
            uri: &str,
            token: &str,
        ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
            testing::call_cookie(
                router,
                Method::GET,
                uri,
                Some(&format!("session={token}")),
                None,
                Vec::new(),
            )
            .await
        }
        let parse = |bytes: axum::body::Bytes| serde_json::from_slice::<Value>(&bytes).unwrap();

        let (status, _, bytes) = get(&app.router, "/api/me", &tutor_token).await;
        let body = parse(bytes);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "tutor");
        assert_eq!(body["name"], "Анна Петрова");
        let (status, _, bytes) = get(&app.router, "/api/me", &student_token).await;
        let body = parse(bytes);
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");
        assert_eq!(body["name"], "Маша");

        let (status, _, _) = get(&app.router, "/api/students", &tutor_token).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, bytes) = get(&app.router, "/api/students", &student_token).await;
        assert_eq!(
            (status, parse(bytes)),
            (StatusCode::FORBIDDEN, json!({ "error": TUTOR_ONLY }))
        );
        let (status, _, _) = get(&app.router, "/api/my", &student_token).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, bytes) = get(&app.router, "/api/my", &tutor_token).await;
        assert_eq!(
            (status, parse(bytes)),
            (StatusCode::FORBIDDEN, json!({ "error": STUDENT_ONLY }))
        );

        // Посторонний с сессией: роль проверяется так же, как с tma.
        state
            .db
            .upsert_user(&crate::models::User {
                id: 777,
                username: None,
                name: "Гость".into(),
            })
            .await
            .unwrap();
        let stranger_token = issue_session(&state.db, 777, now).await.unwrap();
        let (status, _, bytes) = get(&app.router, "/api/me", &stranger_token).await;
        assert_eq!(
            (status, parse(bytes)),
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        // Деактивированный ученик: сессия отозвана — нужен вход.
        testing::student(&state.db, 43, "Петя").await;
        let gone_token = issue_session(&state.db, 43, now).await.unwrap();
        state.db.deactivate_student(43).await.unwrap();
        let (status, _, bytes) = get(&app.router, "/api/me", &gone_token).await;
        assert_eq!(
            (status, parse(bytes)),
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_SESSION }))
        );
    }

    #[tokio::test]
    async fn cookie_rejections() {
        let app = testing::app("auth-cookie-bad").await;
        let state = &app.state;
        state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        async fn get(
            router: &Router,
            cookie: Option<&str>,
        ) -> (StatusCode, axum::http::HeaderMap, axum::body::Bytes) {
            testing::call_cookie(router, Method::GET, "/api/me", cookie, None, Vec::new()).await
        }
        let parse = |bytes: axum::body::Bytes| serde_json::from_slice::<Value>(&bytes).unwrap();
        let err = |text: &str| json!({ "error": text });

        // Совсем без заголовков — прежний NO_AUTH (поведение закреплено тестами).
        let (status, _, bytes) = get(&app.router, None).await;
        assert_eq!((status, parse(bytes)), (StatusCode::UNAUTHORIZED, err(NO_AUTH)));
        // Cookie есть, но сессии в нём нет.
        for cookie in ["other=1", "session=", "session=unknown-token"] {
            let (status, _, bytes) = get(&app.router, Some(cookie)).await;
            assert_eq!(
                (status, parse(bytes)),
                (StatusCode::UNAUTHORIZED, err(NO_SESSION)),
                "{cookie}"
            );
        }
        // Истёкшая сессия: expires_at == now, граница строгая.
        let now = crate::service::now_utc(&state.config);
        let token = new_session_token();
        state
            .db
            .create_session(TUTOR_ID, &session_hash(&token), now, now)
            .await
            .unwrap();
        let (status, _, bytes) = get(&app.router, Some(&format!("session={token}"))).await;
        assert_eq!(
            (status, parse(bytes)),
            (StatusCode::UNAUTHORIZED, err(NO_SESSION))
        );
        // Валидная сессия среди других пар cookie.
        let good = issue_session(&state.db, TUTOR_ID, now).await.unwrap();
        let (status, _, _) = get(&app.router, Some(&format!("a=1; session={good}; b=2"))).await;
        assert_eq!(status, StatusCode::OK);
    }

    fn cookie_parts(token: &str) -> Parts {
        Request::builder()
            .uri("/api/me")
            .header("cookie", format!("session={token}"))
            .body(Body::empty())
            .unwrap()
            .into_parts()
            .0
    }

    fn bearer_parts(token: &str) -> Parts {
        Request::builder()
            .uri("/api/me")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap()
            .into_parts()
            .0
    }

    fn tma_parts(user_id: i64) -> Parts {
        Request::builder()
            .uri("/api/me")
            .header("authorization", format!("tma {}", testing::init_data(user_id)))
            .body(Body::empty())
            .unwrap()
            .into_parts()
            .0
    }

    /// Сессия, выпущенная без кабинета, резолвится правилом 5 в том же снимке;
    /// `tenant_of` отдаёт её кабинет, конфиг и роль.
    #[tokio::test]
    async fn legacy_session_without_tutor_falls_back() {
        let app = testing::app("auth-legacy-session").await;
        let state = &app.state;
        let student = testing::student(&state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&state.config);
        let token = issue_session(&state.db, 42, now).await.unwrap();

        let viewer = state
            .db
            .session_viewer(&session_hash(&token), now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, Some(TUTOR_ID));

        let mut parts = cookie_parts(&token);
        let tenant = tenant_of(&mut parts, state).await.unwrap();
        assert_eq!(tenant.tutor, TUTOR_ID);
        assert_eq!(tenant.db.tenant().unwrap(), TUTOR_ID);
        assert_eq!(tenant.config.id, TUTOR_ID);
        assert_eq!(tenant.user.id, 42);
        let Role::Student(found) = tenant.role else {
            panic!("the legacy session must be a student");
        };
        assert_eq!(found.id, student.id);
    }

    /// Прежняя сессия общей Telegram-only личности не выбирает кабинет:
    /// правило 5 закрывается, а не угадывает владельца.
    #[tokio::test]
    async fn shared_legacy_session_has_no_workspace() {
        let app = testing::app("auth-shared-legacy").await;
        let state = &app.state;
        testing::student(&state.db, 42, "Маша").await;
        let other = testing::second_tutor(&app).await;
        state
            .db
            .scoped(other)
            .add_student(42, "Маша", None)
            .await
            .unwrap();
        let now = crate::service::now_utc(&state.config);
        let token = issue_session(&state.db, 42, now).await.unwrap();

        let viewer = state
            .db
            .session_viewer(&session_hash(&token), now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, None);
        assert!(viewer.student.is_none());

        let mut parts = cookie_parts(&token);
        assert!(matches!(
            tenant_of(&mut parts, state).await,
            Err(ApiError::Forbidden(STRANGER))
        ));
    }

    /// Сохранённый кабинет сессии, который больше не обслуживает пользователя,
    /// отзывает сессию: откат к другому кабинету запрещён.
    #[tokio::test]
    async fn session_with_unserved_tutor_is_unauthorized() {
        let app = testing::app("auth-unserved-session").await;
        let state = &app.state;
        state
            .db
            .upsert_user(&crate::models::User {
                id: 777,
                username: None,
                name: "Гость".into(),
            })
            .await
            .unwrap();
        let now = crate::service::now_utc(&state.config);
        let token = new_session_token();
        state
            .db
            .scoped(TUTOR_ID)
            .create_session(777, &session_hash(&token), now, now + TimeDelta::days(1))
            .await
            .unwrap();

        let viewer = state
            .db
            .session_viewer(&session_hash(&token), now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(viewer.stored_tutor, Some(TUTOR_ID));
        assert_eq!(viewer.tutor, None);

        let mut parts = cookie_parts(&token);
        assert!(matches!(
            Caller::from_request_parts(&mut parts, state).await,
            Err(ApiError::Unauthorized(NO_SESSION))
        ));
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

    /// tma-запрос резолвит кабинет один раз на заявку: второй экстрактор берёт
    /// готовое значение, даже если членство исчезло между вызовами.
    #[tokio::test]
    async fn tma_request_uses_resolved_tutor() {
        let app = testing::app("auth-tma-tutor").await;
        let state = &app.state;
        testing::student(&state.db, 42, "Маша").await;

        let mut parts = tma_parts(42);
        let tenant = tenant_of(&mut parts, state).await.unwrap();
        assert_eq!(tenant.tutor, TUTOR_ID);
        assert_eq!(tenant.db.tenant().unwrap(), TUTOR_ID);
        assert_eq!(tenant.config.id, TUTOR_ID);
        assert!(matches!(tenant.role, Role::Student(_)));

        state.db.deactivate_student(42).await.unwrap();
        // Тот же набор частей: значение из `parts.extensions`, а не новый резолв.
        let again = tenant_of(&mut parts, state).await.unwrap();
        assert_eq!(again.tutor, TUTOR_ID);
        assert!(matches!(again.role, Role::Student(_)));

        // Свежая заявка: членства больше нет — посторонний.
        let mut fresh = tma_parts(42);
        assert!(matches!(
            tenant_of(&mut fresh, state).await,
            Err(ApiError::Forbidden(STRANGER))
        ));
    }

    /// Второй активный кабинет и пользователь с ролями в обоих: родитель в
    /// `TUTOR_ID` и ученик во втором. Новую смешанную пару приложение создать не
    /// даёт, поэтому строки пишутся напрямую — как данные старых баз.
    async fn mixed_role_workspaces(state: &AppState, user_id: i64) -> i64 {
        let now = "2026-12-01T00:00:00Z";
        state
            .db
            .exec_test_sql(&format!(
                "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Борис');
                 INSERT INTO tutors (id, name, status, created_at, activated_at)
                 VALUES (2, 'Борис', 'active', '{now}', '{now}');
                 INSERT INTO users (id, username, name) VALUES ({user_id}, NULL, 'Оба');
                 INSERT INTO parents (user_id, name, created_at, owner_id)
                 VALUES ({user_id}, 'Оба', '{now}', {TUTOR_ID});
                 INSERT INTO students (user_id, name, owner_id)
                 VALUES ({user_id}, 'Оба', 2);
                 UPDATE users SET active_tutor_id = {TUTOR_ID} WHERE id = {user_id};"
            ))
            .await
            .unwrap();
        2
    }

    /// Роль заявки читается только в выбранном кабинете: ученик второго кабинета
    /// не даёт здесь роли ученика, а связанная сессия не переезжает в чужой.
    #[tokio::test]
    async fn mixed_role_records_follow_resolved_workspace() {
        let app = testing::app("auth-mixed-role-scope").await;
        let state = &app.state;
        let now = crate::service::now_utc(&state.config);
        assert_eq!(mixed_role_workspaces(state, 42).await, 2);

        // Mini App: правило 5 выбирает сохранённый кабинет 1, роль — родитель
        // из 1, хотя ученик пользователь только во 2.
        let mut parts = tma_parts(42);
        let tenant = tenant_of(&mut parts, state).await.unwrap();
        assert_eq!(tenant.tutor, TUTOR_ID);
        let Role::Parent(parent) = tenant.role else {
            panic!("tma must resolve the parent of the selected workspace");
        };
        assert_eq!(parent.user_id, 42);

        // Cookie и Bearer, привязанные к кабинету 1, дают ту же роль.
        let a = new_session_token();
        state
            .db
            .scoped(TUTOR_ID)
            .create_session(42, &session_hash(&a), now, now + TimeDelta::days(1))
            .await
            .unwrap();
        for mut parts in [cookie_parts(&a), bearer_parts(&a)] {
            let caller = Caller::from_request_parts(&mut parts, state).await.unwrap();
            let Role::Parent(parent) = caller.role else {
                panic!("the bound session must keep the parent role of its workspace");
            };
            assert_eq!(parent.user_id, 42);
        }

        // Кабинет 2 даёт ученика из 2, а не родителя из 1.
        let b = new_session_token();
        state
            .db
            .scoped(2)
            .create_session(42, &session_hash(&b), now, now + TimeDelta::days(1))
            .await
            .unwrap();
        let mut parts = cookie_parts(&b);
        let caller = Caller::from_request_parts(&mut parts, state).await.unwrap();
        let Role::Student(student) = caller.role else {
            panic!("the session of workspace 2 must be its student");
        };
        assert_eq!(student.user_id, 42);
    }

    /// Регрессия границы аутентификации: личность и роль сессии читаются одним
    /// снимком базы. Пока web-аккаунт привязывается к Telegram, токен получает либо
    /// исходную личность (снимок до привязки), либо объединённую (после неё), но
    /// никогда — аккаунт, занявший освободившийся отрицательный id.
    #[tokio::test]
    async fn session_identity_is_never_a_recycled_account() {
        let app = testing::app("auth-link-recycled").await;
        let state = &app.state;
        let now = crate::service::now_utc(&state.config);

        let web = state
            .db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(web.student.user_id, -1);
        let token = issue_session(&state.db, -1, now).await.unwrap();

        // До привязки настоящий экстрактор возвращает исходную личность.
        let mut parts = cookie_parts(&token);
        let caller = Caller::from_request_parts(&mut parts, state).await.unwrap();
        assert_eq!(caller.user.id, -1);
        assert_eq!(caller.user.first_name, "Маша");
        let Role::Student(student) = caller.role else {
            panic!("the web account must be a student");
        };
        assert_eq!(student.id, web.student.id);

        // Аутентификация идёт одновременно с привязкой к Telegram id 42 и сразу
        // следующим занятием освободившегося id -1 другим аккаунтом.
        state
            .db
            .create_telegram_link("link", -1, now, crate::web_login::expires_at(now))
            .await
            .unwrap();
        let tg = crate::models::User {
            id: 42,
            username: None,
            name: "Маша TG".into(),
        };
        let link_and_reuse = async {
            state.db.accept_telegram_link("link", &tg, now).await.unwrap().unwrap();
            let other = state
                .db
                .create_web_student("Петя", None, "89991234568")
                .await
                .unwrap()
                .unwrap();
            assert_eq!(other.student.user_id, -1);
            other.student.id
        };
        let mut parts = cookie_parts(&token);
        let (caller, other_id) = tokio::join!(
            Caller::from_request_parts(&mut parts, state),
            link_and_reuse,
        );
        let caller = caller.expect("the moved session stays valid");
        let Role::Student(student) = caller.role else {
            panic!("the linked role must stay a student");
        };
        assert_eq!(
            student.id, web.student.id,
            "authenticated as the account that reused the id"
        );
        assert_ne!(student.id, other_id);
        assert_eq!(
            student.user_id, caller.user.id,
            "role record belongs to a different account than the authenticated user"
        );
        match caller.user.id {
            -1 => assert_eq!(caller.user.first_name, "Маша"),
            42 => assert_eq!(caller.user.first_name, "Маша TG"),
            id => panic!("authenticated as users.id {id}"),
        }

        // После привязки тот же токен даёт объединённую личность, а не новый аккаунт.
        let mut parts = cookie_parts(&token);
        let caller = Caller::from_request_parts(&mut parts, state).await.unwrap();
        assert_eq!(caller.user.id, 42);
        assert_eq!(caller.user.first_name, "Маша TG");
        let Role::Student(student) = caller.role else {
            panic!("the linked account must stay a student");
        };
        assert_eq!(student.id, web.student.id);

        // Новый аккаунт после привязки имеет свою согласованную личность.
        let fresh = issue_session(&state.db, -1, now).await.unwrap();
        let mut parts = cookie_parts(&fresh);
        let caller = Caller::from_request_parts(&mut parts, state).await.unwrap();
        let Role::Student(student) = caller.role else {
            panic!("the new account must be a student");
        };
        assert_eq!(caller.user.id, -1);
        assert_eq!(caller.user.first_name, "Петя");
        assert_eq!(student.id, other_id);
    }

    #[tokio::test]
    async fn tma_precedence() {
        let app = testing::app("auth-tma-precedence").await;
        let state = &app.state;
        testing::student(&state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&state.config);
        let student_token = issue_session(&state.db, 42, now).await.unwrap();
        let cookie = format!("session={student_token}");

        async fn both(router: &Router, auth: &str, cookie: &str) -> (StatusCode, Value) {
            let request = Request::builder()
                .uri("/api/me")
                .header("authorization", auth)
                .header("cookie", cookie)
                .body(Body::empty())
                .unwrap();
            let response = router.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        }

        // Заголовок tma важнее cookie: роль берётся из initData.
        let (status, body) = both(
            &app.router,
            &format!("tma {}", testing::init_data(TUTOR_ID)),
            &cookie,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "tutor");

        // Неверная подпись tma — своя ошибка, без отката к валидной cookie.
        let user = json!({"id": TUTOR_ID, "first_name": "Анна"}).to_string();
        let date = chrono::Utc::now().timestamp().to_string();
        let bad = testing::sign(&[("user", &user), ("auth_date", &date)], "0:other");
        let (status, body) = both(&app.router, &format!("tma {bad}"), &cookie).await;
        assert_eq!(
            (status, body),
            (StatusCode::UNAUTHORIZED, json!({ "error": BAD_AUTH }))
        );

        // Валидный tma работает даже с истёкшей cookie: она не читается вовсе.
        let expired = new_session_token();
        state
            .db
            .create_session(42, &session_hash(&expired), now, now)
            .await
            .unwrap();
        let (status, body) = both(
            &app.router,
            &format!("tma {}", testing::init_data(42)),
            &format!("session={expired}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");
    }

    /// GET с произвольным Authorization и/или cookie; тело — JSON или Null.
    async fn call_auth(
        router: &Router,
        uri: &str,
        auth: Option<&str>,
        cookie: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().uri(uri);
        if let Some(auth) = auth {
            request = request.header("authorization", auth);
        }
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let response = router.clone().oneshot(request.body(Body::empty()).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, body)
    }

    #[tokio::test]
    async fn bearer_login_roles() {
        let app = testing::app("auth-bearer-roles").await;
        let state = &app.state;
        // Внешние ключи включены: строка пользователя нужна и репетитору.
        state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        testing::student(&state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&state.config);
        let tutor_token = issue_session(&state.db, TUTOR_ID, now).await.unwrap();
        let student_token = issue_session(&state.db, 42, now).await.unwrap();
        let bearer = |token: &str| format!("Bearer {token}");

        let (status, body) =
            call_auth(&app.router, "/api/me", Some(&bearer(&tutor_token)), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "tutor");
        assert_eq!(body["name"], "Анна Петрова");
        let (status, body) =
            call_auth(&app.router, "/api/me", Some(&bearer(&student_token)), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");
        assert_eq!(body["name"], "Маша");

        let (status, body) =
            call_auth(&app.router, "/api/students", Some(&bearer(&student_token)), None).await;
        assert_eq!(
            (status, body),
            (StatusCode::FORBIDDEN, json!({ "error": TUTOR_ONLY }))
        );
        let (status, _) =
            call_auth(&app.router, "/api/students", Some(&bearer(&tutor_token)), None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) =
            call_auth(&app.router, "/api/my", Some(&bearer(&tutor_token)), None).await;
        assert_eq!(
            (status, body),
            (StatusCode::FORBIDDEN, json!({ "error": STUDENT_ONLY }))
        );
        let (status, _) =
            call_auth(&app.router, "/api/my", Some(&bearer(&student_token)), None).await;
        assert_eq!(status, StatusCode::OK);

        // Посторонний с сессией: роль проверяется так же, как с tma.
        state
            .db
            .upsert_user(&crate::models::User {
                id: 777,
                username: None,
                name: "Гость".into(),
            })
            .await
            .unwrap();
        let stranger_token = issue_session(&state.db, 777, now).await.unwrap();
        let (status, body) =
            call_auth(&app.router, "/api/me", Some(&bearer(&stranger_token)), None).await;
        assert_eq!(
            (status, body),
            (StatusCode::FORBIDDEN, json!({ "error": STRANGER }))
        );

        // Деактивированный ученик: сессия отозвана — нужен вход.
        testing::student(&state.db, 43, "Петя").await;
        let gone_token = issue_session(&state.db, 43, now).await.unwrap();
        state.db.deactivate_student(43).await.unwrap();
        let (status, body) =
            call_auth(&app.router, "/api/me", Some(&bearer(&gone_token)), None).await;
        assert_eq!(
            (status, body),
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_SESSION }))
        );
    }

    #[tokio::test]
    async fn bearer_rejections() {
        let app = testing::app("auth-bearer-bad").await;
        let state = &app.state;
        state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        let err = |text: &str| json!({ "error": text });

        // Неизвестный токен — нужен вход.
        let (status, body) =
            call_auth(&app.router, "/api/me", Some("Bearer unknown-token"), None).await;
        assert_eq!((status, body), (StatusCode::UNAUTHORIZED, err(NO_SESSION)));
        // Истёкшая сессия: expires_at == now, граница строгая.
        let now = crate::service::now_utc(&state.config);
        let token = new_session_token();
        state
            .db
            .create_session(TUTOR_ID, &session_hash(&token), now, now)
            .await
            .unwrap();
        let (status, body) =
            call_auth(&app.router, "/api/me", Some(&format!("Bearer {token}")), None).await;
        assert_eq!((status, body), (StatusCode::UNAUTHORIZED, err(NO_SESSION)));
        // Неизвестная схема и пустой Bearer игнорируются — как без cookie: NO_AUTH.
        let (status, body) = call_auth(&app.router, "/api/me", Some("Basic abc"), None).await;
        assert_eq!((status, body), (StatusCode::UNAUTHORIZED, err(NO_AUTH)));
        let (status, body) = call_auth(&app.router, "/api/me", Some("Bearer "), None).await;
        assert_eq!((status, body), (StatusCode::UNAUTHORIZED, err(NO_AUTH)));
        // Валидная cookie работает, когда схема не tma и не Bearer.
        let good = issue_session(&state.db, TUTOR_ID, now).await.unwrap();
        let (status, _) = call_auth(
            &app.router,
            "/api/me",
            Some("Basic abc"),
            Some(&format!("session={good}")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn bearer_precedence() {
        let app = testing::app("auth-bearer-precedence").await;
        let state = &app.state;
        state
            .db
            .upsert_user(&crate::models::User {
                id: TUTOR_ID,
                username: None,
                name: "Анна Петрова".into(),
            })
            .await
            .unwrap();
        testing::student(&state.db, 42, "Маша").await;
        let now = crate::service::now_utc(&state.config);
        let tutor_token = issue_session(&state.db, TUTOR_ID, now).await.unwrap();
        let student_token = issue_session(&state.db, 42, now).await.unwrap();
        let bearer = format!("Bearer {student_token}");
        let cookie = format!("session={student_token}");

        // Bearer важнее cookie: роль берётся из студенческого токена.
        let (status, body) = call_auth(
            &app.router,
            "/api/me",
            Some(&bearer),
            Some(&format!("session={tutor_token}")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["role"], "student");

        // Неверный Bearer — своя ошибка, без отката к валидной cookie.
        let (status, body) = call_auth(
            &app.router,
            "/api/me",
            Some("Bearer unknown-token"),
            Some(&format!("session={tutor_token}")),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::UNAUTHORIZED, json!({ "error": NO_SESSION }))
        );

        // tma важнее Bearer и cookie: роль берётся из initData.
        let request = Request::builder()
            .uri("/api/me")
            .header("authorization", format!("tma {}", testing::init_data(TUTOR_ID)))
            .header("authorization", bearer.as_str())
            .header("cookie", cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["role"], "tutor");

        // Неверная подпись tma — своя ошибка, без отката к валидному Bearer.
        let user = json!({"id": TUTOR_ID, "first_name": "Анна"}).to_string();
        let date = chrono::Utc::now().timestamp().to_string();
        let bad = testing::sign(&[("user", &user), ("auth_date", &date)], "0:other");
        let request = Request::builder()
            .uri("/api/me")
            .header("authorization", format!("tma {bad}"))
            .header("authorization", bearer.as_str())
            .header("cookie", cookie.as_str())
            .body(Body::empty())
            .unwrap();
        let response = app.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            (status, body),
            (StatusCode::UNAUTHORIZED, json!({ "error": BAD_AUTH }))
        );
    }
}
