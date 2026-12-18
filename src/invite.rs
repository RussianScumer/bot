//! Приглашения: репетитор отправляет ссылку `t.me/<бот>?start=<токен>`, ученик нажимает
//! «Start», бот получает `/start <токен>` и сразу добавляет его в список.

use crate::models::Invite;
use chrono::{DateTime, TimeDelta, Utc};
use rand::distr::{Alphanumeric, SampleString};

/// Длина токена. 20 символов из 62 — около 119 бит: ссылку не подобрать перебором.
/// Telegram принимает в параметре до 64 символов: латиницу, цифры, «_» и «-».
pub const TOKEN_LEN: usize = 20;

/// Сколько дней действует приглашение.
pub const VALID_DAYS: i64 = 7;

/// Почему приглашение нельзя принять.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InviteError {
    NotFound,
    Used,
    Expired,
    /// Пользователь уже активный ученик другого приглашения.
    AlreadyStudent,
    /// Пользователь уже активный родитель другого приглашения.
    AlreadyParent,
}

/// Случайный токен из латиницы и цифр. `rand::rng()` — криптографически стойкий генератор.
pub fn new_token() -> String {
    Alphanumeric.sample_string(&mut rand::rng(), TOKEN_LEN)
}

/// До какого момента действует приглашение, созданное в `now`.
pub fn expires_at(now: DateTime<Utc>) -> DateTime<Utc> {
    now + TimeDelta::days(VALID_DAYS)
}

/// Можно ли принять приглашение в момент `now`.
pub fn check(invite: &Invite, now: DateTime<Utc>) -> Result<(), InviteError> {
    if invite.used_by.is_some() {
        return Err(InviteError::Used);
    }
    if now >= invite.expires_at {
        return Err(InviteError::Expired);
    }
    Ok(())
}

/// Можно ли принять приглашение `user_id` в момент `now`; `true` — повторное
/// принятие тем же пользователем.
///
/// Первое принятие — как `check`. Повтор разрешён, пока приглашение не истекло:
/// ссылка идемпотентна для того, кто её уже принял, и реактивирует его запись
/// (так же, как `add_student`). Чужое принятие — `Used`, просроченное — `Expired`,
/// в том числе при повторе.
pub fn check_accepting(
    invite: &Invite,
    user_id: i64,
    now: DateTime<Utc>,
) -> Result<bool, InviteError> {
    if invite.used_by == Some(user_id) {
        return if now >= invite.expires_at {
            Err(InviteError::Expired)
        } else {
            Ok(true)
        };
    }
    check(invite, now)?;
    Ok(false)
}

pub fn link(bot_username: &str, token: &str) -> String {
    format!("https://t.me/{bot_username}?start={token}")
}

/// Разбирает аргументы `/invite <имя>[, заметка]`. Имя может быть из нескольких слов,
/// поэтому заметка отделяется запятой.
pub fn parse_args(args: &str) -> Result<(&str, Option<&str>), &'static str> {
    const USAGE: &str = "Использование: /invite <имя>[, заметка], например /invite Маша, 9 класс";

    let (name, note) = match args.split_once(',') {
        Some((name, note)) => (name, Some(note)),
        None => (args, None),
    };
    let name = name.trim();
    if name.is_empty() {
        return Err(USAGE);
    }
    let note = note.map(str::trim).filter(|note| !note.is_empty());
    Ok((name, note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::InviteKind;
    use chrono::TimeZone;

    #[test]
    fn tokens_are_long_random_and_telegram_safe() {
        let a = new_token();
        let b = new_token();
        assert_eq!(a.len(), TOKEN_LEN);
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(a, b);
    }

    fn invite(used_by: Option<i64>) -> Invite {
        let created_at = Utc.with_ymd_and_hms(2026, 10, 23, 12, 0, 0).unwrap();
        Invite {
            id: 1,
            token_hash: "abc".to_string(),
            name: "Маша".to_string(),
            note: None,
            kind: InviteKind::Student,
            created_at,
            expires_at: expires_at(created_at),
            used_by,
        }
    }

    #[test]
    fn check_reports_each_reason() {
        let fresh = invite(None);
        assert_eq!(check(&fresh, fresh.created_at), Ok(()));
        let last_second = fresh.expires_at - TimeDelta::seconds(1);
        assert_eq!(check(&fresh, last_second), Ok(()));
        assert_eq!(check(&fresh, fresh.expires_at), Err(InviteError::Expired));
        // Использованное — «использовано», даже если заодно и просрочено.
        let used = invite(Some(42));
        assert_eq!(check(&used, used.created_at), Err(InviteError::Used));
        assert_eq!(check(&used, used.expires_at), Err(InviteError::Used));
    }

    #[test]
    fn accepting_allows_retry_until_expiry() {
        let fresh = invite(None);
        let used = invite(Some(42));
        // Тот же пользователь: повтор разрешён до истечения и не после.
        assert_eq!(check_accepting(&used, 42, used.created_at), Ok(true));
        assert_eq!(
            check_accepting(&used, 42, used.expires_at),
            Err(InviteError::Expired)
        );
        // Чужой и свежее приглашение — как `check`.
        assert_eq!(
            check_accepting(&used, 43, used.created_at),
            Err(InviteError::Used)
        );
        assert_eq!(check_accepting(&fresh, 42, fresh.created_at), Ok(false));
        assert_eq!(
            check_accepting(&fresh, 42, fresh.expires_at),
            Err(InviteError::Expired)
        );
    }

    #[test]
    fn parse_invite_args() {
        assert_eq!(parse_args(" Маша "), Ok(("Маша", None)));
        assert_eq!(
            parse_args("Маша Петрова, 9 класс, алгебра"),
            Ok(("Маша Петрова", Some("9 класс, алгебра")))
        );
        assert_eq!(parse_args("Маша,  "), Ok(("Маша", None)));
        assert!(parse_args("").is_err());
        assert!(parse_args(" , заметка").is_err());
    }

    #[test]
    fn link_format() {
        assert_eq!(
            link("tutor_bot", "AbC123"),
            "https://t.me/tutor_bot?start=AbC123"
        );
    }
}
