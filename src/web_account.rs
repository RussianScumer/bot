//! Вход без Telegram: нормализация телефона-логина, генерация и проверка пароля.
//! В базе хранится только argon2-хеш, открытый пароль показывается один раз.

use argon2::{
    password_hash::{phc::PasswordHash, PasswordHasher, PasswordVerifier},
    Argon2,
};
use rand::distr::{Distribution, Uniform};

/// Алфавит пароля: латиница и цифры без похожих символов `0`, `O`, `1`, `l`, `I` — 57 штук.
const ALPHABET: &[u8] = b"23456789abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ";

/// Длина пароля: 10 символов из 57 — около 58 бит, перебором не подобрать.
pub const PASSWORD_LEN: usize = 10;

/// Почему нельзя создать вход по телефону.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebAccountError {
    BadPhone,
    LoginTaken,
}

/// Логин из телефона: убираем `+`, пробел, `-`, `(`, `)`, оставляем 10–15 цифр.
/// Российские 11 цифр с ведущей `8` приводим к `7`. Любой другой символ — `None`.
pub fn normalize_phone(raw: &str) -> Option<String> {
    let mut digits = String::new();
    for c in raw.chars() {
        match c {
            '+' | ' ' | '-' | '(' | ')' => {}
            '0'..='9' => digits.push(c),
            _ => return None,
        }
    }
    if !(10..=15).contains(&digits.len()) {
        return None;
    }
    if digits.len() == 11 && digits.starts_with('8') {
        digits.replace_range(..1, "7");
    }
    Some(digits)
}

/// Случайный пароль из алфавита без похожих символов. `rand::rng()` — криптографически
/// стойкий генератор (как `invite::new_token`); `Uniform` не даёт смещения по модулю.
pub fn new_password() -> String {
    let dist = Uniform::new(0, ALPHABET.len()).expect("алфавит не пуст");
    dist.sample_iter(&mut rand::rng())
        .take(PASSWORD_LEN)
        .map(|i| ALPHABET[i] as char)
        .collect()
}

/// Argon2id с параметрами по умолчанию, соль генерируется внутри. Возвращает PHC-строку.
pub fn hash_password(password: &str) -> anyhow::Result<String> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes())?
        .to_string())
}

/// Проверка пароля по PHC-строке из базы. Испорченный хеш — просто `false`.
pub fn verify_password(password: &str, phc: &str) -> bool {
    let Ok(hash) = PasswordHash::new(phc) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &hash)
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_phone_table() {
        let cases = [
            ("+7 (999) 123-45-67", Some("79991234567")),
            ("89991234567", Some("79991234567")),
            ("8 (999) 123 45 67", Some("79991234567")),
            ("79991234567", Some("79991234567")),
            ("79991234567 ", Some("79991234567")),
            ("9991234567", Some("9991234567")),
            // Правило «8 → 7» только для ровно 11 цифр.
            ("8999123456", Some("8999123456")),
            ("123456789012345", Some("123456789012345")),
            ("812345678901", Some("812345678901")),
            ("", None),
            ("123456789", None),
            ("1234567890123456", None),
            ("+7 (999) 123-45-67 доб. 5", None),
            ("7.999.123", None),
            // Неразрывный пробел не убирается: только обычный ASCII-пробел.
            ("7 999 123 45 67\u{00A0}", None),
        ];
        for (raw, expected) in cases {
            assert_eq!(
                normalize_phone(raw),
                expected.map(str::to_string),
                "телефон {raw:?}"
            );
        }
    }

    #[test]
    fn passwords_use_safe_alphabet() {
        let mut prev = new_password();
        for _ in 0..50 {
            let password = new_password();
            assert_eq!(password.len(), PASSWORD_LEN);
            for c in password.chars() {
                assert!(c.is_ascii() && ALPHABET.contains(&(c as u8)), "символ {c:?}");
                assert!(!matches!(c, '0' | 'O' | '1' | 'l' | 'I'));
            }
            assert_ne!(password, prev);
            prev = password;
        }
    }

    #[test]
    fn hash_verify_round_trip() {
        let phc = hash_password("пароль123").unwrap();
        assert!(phc.starts_with("$argon2id$"));
        assert!(verify_password("пароль123", &phc));
        assert!(!verify_password("другой", &phc));

        // Соль случайная: второй хеш того же пароля другой, но тоже проверяется.
        let other = hash_password("пароль123").unwrap();
        assert_ne!(other, phc);
        assert!(verify_password("пароль123", &other));

        // Испорченный хеш — просто false, без паники.
        assert!(!verify_password("пароль123", ""));
        assert!(!verify_password("пароль123", "мусор"));
        assert!(!verify_password("пароль123", &phc[..10]));
    }
}