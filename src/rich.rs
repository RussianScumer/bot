//! HTML-текст уведомлений с `<tg-time>`: два представления одного сообщения.
//!
//! HTML разбирает сам сервер Telegram, teloxide ничего нового не нужно. В `plain`
//! лежит то, что видят push и старые клиенты, в `html` — то, что Telegram отрисует
//! с учётом часового пояса читателя. `prefix`/`suffix` принимают только статичный,
//! уже HTML-безопасный текст.
use chrono::{DateTime, Utc};

/// Формат `<tg-time>`: время, например `17:00`.
pub const FORMAT_TIME: &str = "t";

/// Формат `<tg-time>`: день недели и время, например `вт 17:00`.
pub const FORMAT_WEEKDAY_TIME: &str = "wt";

/// Текст уведомления в двух представлениях: `plain` для push и логов, `html` для Telegram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub plain: String,
    pub html: Option<String>,
}

impl Notice {
    /// Обычное уведомление: HTML нет, отправляется как раньше.
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            plain: text.into(),
            html: None,
        }
    }

    /// Уведомление с HTML-версией: Telegram получает `html`, push — `plain`.
    pub fn rich(plain: impl Into<String>, html: impl Into<String>) -> Self {
        Self {
            plain: plain.into(),
            html: Some(html.into()),
        }
    }

    /// Добавляет `prefix` в начало. Аргумент должен быть статичным и HTML-безопасным.
    pub fn prefix(self, prefix: &str) -> Self {
        Self {
            plain: format!("{prefix}{}", self.plain),
            html: self.html.map(|html| format!("{prefix}{html}")),
        }
    }

    /// Добавляет `suffix` в конец. Аргумент должен быть статичным и HTML-безопасным.
    pub fn suffix(self, suffix: &str) -> Self {
        Self {
            plain: format!("{}{suffix}", self.plain),
            html: self.html.map(|html| format!("{html}{suffix}")),
        }
    }
}

/// Экранирует `&`, `<`, `>` — сначала `&`, чтобы не экранировать свои же сущности.
pub fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Собирает `<tg-time>`: сервер Telegram отрисует момент в часовом поясе читателя,
/// а клиент без поддержки покажет экранированный `fallback`.
pub fn tag(at: DateTime<Utc>, format: &str, fallback: &str) -> String {
    format!(
        "<tg-time unix=\"{}\" format=\"{format}\">{}</tg-time>",
        at.timestamp(),
        escape(fallback)
    )
}

impl From<&str> for Notice {
    fn from(text: &str) -> Self {
        Self::plain(text)
    }
}

impl From<String> for Notice {
    fn from(text: String) -> Self {
        Self::plain(text)
    }
}

impl From<&String> for Notice {
    fn from(text: &String) -> Self {
        Self::plain(text)
    }
}

impl From<&Notice> for Notice {
    fn from(notice: &Notice) -> Self {
        notice.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn at() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 3, 17, 0, 0).unwrap()
    }

    #[test]
    fn escape_replaces_signs_in_order() {
        assert_eq!(escape("a<b&c>d"), "a&lt;b&amp;c&gt;d");
        assert_eq!(escape("17:00"), "17:00");
    }

    #[test]
    fn tag_has_unix_format_and_escaped_fallback() {
        assert_eq!(
            tag(at(), FORMAT_TIME, "17:00"),
            "<tg-time unix=\"1793725200\" format=\"t\">17:00</tg-time>"
        );
        assert_eq!(
            tag(at(), FORMAT_WEEKDAY_TIME, "вт <17>"),
            "<tg-time unix=\"1793725200\" format=\"wt\">вт &lt;17&gt;</tg-time>"
        );
    }

    #[test]
    fn prefix_and_suffix_touch_both_fields() {
        let notice = Notice::rich("урок", "<b>урок</b>")
            .prefix("Напоминание: ")
            .suffix("\nМатериалы к уроку ниже");
        assert_eq!(notice.plain, "Напоминание: урок\nМатериалы к уроку ниже");
        assert_eq!(
            notice.html.as_deref(),
            Some("Напоминание: <b>урок</b>\nМатериалы к уроку ниже")
        );
        let plain = Notice::plain("урок").prefix("A").suffix("B");
        assert_eq!(plain.html, None);
    }

    #[test]
    fn strings_convert_to_plain_notices() {
        assert_eq!(Notice::from("a"), Notice::plain("a"));
        assert_eq!(Notice::from(String::from("b")), Notice::plain("b"));
        let owned = String::from("c");
        assert_eq!(Notice::from(&owned), Notice::plain("c"));
        let rich = Notice::rich("p", "h");
        assert_eq!(Notice::from(&rich), rich);
    }
}
