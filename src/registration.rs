//! Создание кабинета репетитора: проверка названия и часового пояса и общая
//! точка входа для Mini App и будущего мастера в боте.
//!
//! Личность доказывает вызывающий (подпись `initData` или бот); модуль не
//! проверяет `initData`, не создаёт вход по паролю и не решает, открыта ли
//! регистрация. Это единственный провижинер кабинета, поэтому SQL и транзакция
//! живут в `Db::register_tutor` (и его варианте для черновика чата), а здесь
//! только проверки и вызов.
use crate::{
    config::parse_zone,
    db::Db,
    models::{AppSettings, SignupRefusal, Workspace},
};
use anyhow::Result;
use chrono_tz::Tz;

/// Название кабинета: от 1 до 80 символов после trim.
pub const MAX_WORKSPACE_NAME: usize = 80;

/// Проверяет название кабинета и возвращает его без пробелов по краям.
pub fn workspace_name(raw: &str) -> Result<String, SignupRefusal> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > MAX_WORKSPACE_NAME {
        return Err(SignupRefusal::InvalidName);
    }
    Ok(name.to_string())
}

/// Разбирает часовой пояс кабинета: только имя `chrono-tz` (`Europe/Moscow`).
pub fn workspace_zone(raw: &str) -> Result<Tz, SignupRefusal> {
    parse_zone("Часовой пояс", raw)
        .map_err(|err| SignupRefusal::InvalidTimezone(err.to_string()))
}

/// Разобранные и проверенные значения кабинета.
struct Prepared {
    name: String,
    user_name: String,
    seed: AppSettings,
}

/// Проверяет имя и пояс, подставляет пояс в настройки и имя пользователя.
fn prepare(
    user_name: &str,
    workspace_name: &str,
    timezone: &str,
    seed: &AppSettings,
) -> Result<Prepared, SignupRefusal> {
    let name = self::workspace_name(workspace_name)?;
    let zone = workspace_zone(timezone)?;
    let mut seed = seed.clone();
    seed.timezone = zone.name().to_string();
    let trimmed = user_name.trim();
    let user_name = if trimmed.is_empty() { name.clone() } else { trimmed.to_string() };
    Ok(Prepared { name, user_name, seed })
}

/// Создаёт кабинет репетитора: проверяет запрос, подставляет часовой пояс в
/// настройки и зовёт атомарную запись `Db::register_tutor`. Пустое имя
/// пользователя заменяется названием кабинета.
pub async fn register_tutor(
    db: &Db,
    user_id: i64,
    user_name: &str,
    workspace_name: &str,
    timezone: &str,
    seed: &AppSettings,
) -> Result<Result<Workspace, SignupRefusal>> {
    let prepared = match prepare(user_name, workspace_name, timezone, seed) {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Err(refusal)),
    };
    db.register_tutor(user_id, &prepared.user_name, &prepared.name, &prepared.seed)
        .await
}

/// Создаёт кабинет из подтверждения чата: те же проверки, но `Db` под блокировкой
/// своей транзакции проверяет, что черновик всё ещё на шаге подтверждения, свеж
/// и принадлежит нажатому сообщению. `None` — черновик устарел, записи не было.
pub async fn register_tutor_from_draft(
    db: &Db,
    user_id: i64,
    user_name: &str,
    workspace_name: &str,
    timezone: &str,
    seed: &AppSettings,
    prompt_message_id: Option<i64>,
) -> Result<Option<Result<Workspace, SignupRefusal>>> {
    let prepared = match prepare(user_name, workspace_name, timezone, seed) {
        Ok(prepared) => prepared,
        Err(refusal) => return Ok(Some(Err(refusal))),
    };
    db.register_tutor_from_draft(
        user_id,
        &prepared.user_name,
        &prepared.name,
        &prepared.seed,
        prompt_message_id,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::{workspace_name, workspace_zone, MAX_WORKSPACE_NAME};
    use crate::models::SignupRefusal;

    #[test]
    fn register_rejects_name_and_timezone() {
        assert_eq!(workspace_name("   "), Err(SignupRefusal::InvalidName));
        let too_long = "я".repeat(MAX_WORKSPACE_NAME + 1);
        assert_eq!(workspace_name(&too_long), Err(SignupRefusal::InvalidName));
        let longest = "я".repeat(MAX_WORKSPACE_NAME);
        assert_eq!(
            workspace_name(&format!("  {longest}  ")),
            Ok(longest)
        );
        assert!(matches!(
            workspace_zone("Марс"),
            Err(SignupRefusal::InvalidTimezone(_))
        ));
        assert_eq!(
            workspace_zone("Europe/Moscow").unwrap().name(),
            "Europe/Moscow"
        );
    }
}