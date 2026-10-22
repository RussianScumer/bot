//! Данные inline-кнопок. Telegram ограничивает `callback_data` 64 байтами, поэтому
//! здесь только id, даты и числа: имена и прочий текст бот достаёт из базы при нажатии.
//!
//! Формат: короткий префикс варианта и поля через двоеточие, например `tm:42:202611031700`.
//! Дата пишется как `ГГГГММДД`, дата со временем как `ГГГГММДДЧЧММ` (секунды не хранятся),
//! повтор как число недель (1 — разово), флаги как 0 или 1.
//!
//! Эти строки присылает клиент, и подделать их несложно. Разобранный `Action` — просьба,
//! а не приказ: обработчик проверяет, кто нажал, что урок существует и что время свободно.

use chrono::{NaiveDate, NaiveDateTime};
use std::fmt;
use std::str::FromStr;

/// Лимит Telegram на `callback_data`.
pub const MAX_CALLBACK_BYTES: usize = 64;

const DATE: &str = "%Y%m%d";
const DATE_TIME: &str = "%Y%m%d%H%M";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Запись урока: выбран ученик.
    PickStudent { student_id: i64 },
    /// Запись урока: выбран день.
    PickDay { student_id: i64, date: NaiveDate },
    /// Запись урока: выбрано время начала.
    PickTime {
        student_id: i64,
        start: NaiveDateTime,
    },
    /// Запись урока: выбрано число недель, 1 — разовый урок.
    PickRepeat {
        student_id: i64,
        start: NaiveDateTime,
        weeks: u32,
    },
    /// Создать серию; `skip_taken` — пропустить занятые даты вместо отказа.
    ConfirmSeries {
        student_id: i64,
        start: NaiveDateTime,
        weeks: u32,
        skip_taken: bool,
    },
    /// Отменить урок; `whole_series` — вместе со всеми следующими уроками серии.
    CancelLesson { lesson_id: i64, whole_series: bool },
    /// Перенести урок на новое время.
    Reschedule {
        lesson_id: i64,
        start: NaiveDateTime,
    },
    /// Показать неделю, начинающуюся с `monday`.
    Week { monday: NaiveDate },
    /// Бросить текущий диалог.
    Abort,
}

/// Почему строка не распознана как `Action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseActionError {
    /// Префикс не принадлежит ни одному варианту.
    UnknownPrefix,
    /// Префикс известен, но полей больше или меньше, чем нужно.
    WrongFieldCount,
    /// Поле не число.
    BadNumber,
    /// Поле не дата или такой даты не бывает.
    BadDate,
    /// Флаг не 0 и не 1.
    BadFlag,
}

impl fmt::Display for ParseActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self {
            ParseActionError::UnknownPrefix => "unknown prefix",
            ParseActionError::WrongFieldCount => "wrong number of fields",
            ParseActionError::BadNumber => "bad number",
            ParseActionError::BadDate => "bad date",
            ParseActionError::BadFlag => "bad flag",
        };
        write!(f, "unrecognized callback data: {reason}")
    }
}

impl std::error::Error for ParseActionError {}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Action::PickStudent { student_id } => write!(f, "st:{student_id}"),
            Action::PickDay { student_id, date } => {
                write!(f, "dy:{student_id}:{}", date.format(DATE))
            }
            Action::PickTime { student_id, start } => {
                write!(f, "tm:{student_id}:{}", start.format(DATE_TIME))
            }
            Action::PickRepeat {
                student_id,
                start,
                weeks,
            } => write!(f, "rp:{student_id}:{}:{weeks}", start.format(DATE_TIME)),
            Action::ConfirmSeries {
                student_id,
                start,
                weeks,
                skip_taken,
            } => write!(
                f,
                "ok:{student_id}:{}:{weeks}:{}",
                start.format(DATE_TIME),
                u8::from(skip_taken)
            ),
            Action::CancelLesson {
                lesson_id,
                whole_series,
            } => write!(f, "cl:{lesson_id}:{}", u8::from(whole_series)),
            Action::Reschedule { lesson_id, start } => {
                write!(f, "mv:{lesson_id}:{}", start.format(DATE_TIME))
            }
            Action::Week { monday } => write!(f, "wk:{}", monday.format(DATE)),
            Action::Abort => write!(f, "x"),
        }
    }
}

impl FromStr for Action {
    type Err = ParseActionError;

    fn from_str(s: &str) -> Result<Action, ParseActionError> {
        let parts: Vec<&str> = s.split(':').collect();
        let action = match parts.as_slice() {
            ["st", id] => Action::PickStudent {
                student_id: number(id)?,
            },
            ["dy", id, date] => Action::PickDay {
                student_id: number(id)?,
                date: day(date)?,
            },
            ["tm", id, start] => Action::PickTime {
                student_id: number(id)?,
                start: moment(start)?,
            },
            ["rp", id, start, weeks] => Action::PickRepeat {
                student_id: number(id)?,
                start: moment(start)?,
                weeks: number(weeks)?,
            },
            ["ok", id, start, weeks, skip] => Action::ConfirmSeries {
                student_id: number(id)?,
                start: moment(start)?,
                weeks: number(weeks)?,
                skip_taken: flag(skip)?,
            },
            ["cl", id, whole] => Action::CancelLesson {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
            },
            ["mv", id, start] => Action::Reschedule {
                lesson_id: number(id)?,
                start: moment(start)?,
            },
            ["wk", monday] => Action::Week {
                monday: day(monday)?,
            },
            ["x"] => Action::Abort,
            [prefix, ..] if PREFIXES.contains(prefix) => {
                return Err(ParseActionError::WrongFieldCount);
            }
            _ => return Err(ParseActionError::UnknownPrefix),
        };
        Ok(action)
    }
}

/// Префиксы всех вариантов: отличают лишние или недостающие поля от чужого префикса.
const PREFIXES: [&str; 9] = ["st", "dy", "tm", "rp", "ok", "cl", "mv", "wk", "x"];

/// Только цифры, с минусом для отрицательных: без `+` и пробелов, которые пропускает `parse`.
fn number<T: FromStr>(s: &str) -> Result<T, ParseActionError> {
    let digits = s.strip_prefix('-').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ParseActionError::BadNumber);
    }
    s.parse().map_err(|_| ParseActionError::BadNumber)
}

/// Дата `ГГГГММДД`. Длина проверяется отдельно: `%Y` без разделителей съел бы лишние цифры.
fn day(s: &str) -> Result<NaiveDate, ParseActionError> {
    if s.len() != 8 {
        return Err(ParseActionError::BadDate);
    }
    NaiveDate::parse_from_str(s, DATE).map_err(|_| ParseActionError::BadDate)
}

/// Дата со временем `ГГГГММДДЧЧММ`.
fn moment(s: &str) -> Result<NaiveDateTime, ParseActionError> {
    if s.len() != 12 {
        return Err(ParseActionError::BadDate);
    }
    NaiveDateTime::parse_from_str(s, DATE_TIME).map_err(|_| ParseActionError::BadDate)
}

fn flag(s: &str) -> Result<bool, ParseActionError> {
    match s {
        "0" => Ok(false),
        "1" => Ok(true),
        _ => Err(ParseActionError::BadFlag),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    /// Все варианты, в том числе с самыми длинными значениями полей.
    fn all_actions() -> Vec<Action> {
        let start = dt("2026-11-03 17:00");
        vec![
            Action::PickStudent { student_id: 42 },
            Action::PickDay {
                student_id: 42,
                date: date("2026-11-03"),
            },
            Action::PickTime {
                student_id: 42,
                start,
            },
            Action::PickRepeat {
                student_id: 42,
                start,
                weeks: 1,
            },
            Action::ConfirmSeries {
                student_id: 42,
                start,
                weeks: 8,
                skip_taken: true,
            },
            Action::ConfirmSeries {
                student_id: 42,
                start: dt("2027-01-05 09:05"),
                weeks: 8,
                skip_taken: false,
            },
            Action::CancelLesson {
                lesson_id: 7,
                whole_series: false,
            },
            Action::CancelLesson {
                lesson_id: 7,
                whole_series: true,
            },
            Action::Reschedule {
                lesson_id: 7,
                start: dt("2026-12-31 23:59"),
            },
            Action::Week {
                monday: date("2026-11-02"),
            },
            Action::Abort,
            // Самая длинная строка: максимальные по длине числа.
            Action::ConfirmSeries {
                student_id: i64::MIN,
                start,
                weeks: u32::MAX,
                skip_taken: true,
            },
            Action::CancelLesson {
                lesson_id: i64::MAX,
                whole_series: true,
            },
        ]
    }

    #[test]
    fn every_action_round_trips_within_limit() {
        for action in all_actions() {
            let data = action.to_string();
            assert!(
                data.len() <= MAX_CALLBACK_BYTES,
                "{data} длиннее {MAX_CALLBACK_BYTES} байт: {}",
                data.len()
            );
            assert_eq!(data.parse::<Action>(), Ok(action), "строка {data}");
        }
    }

    #[test]
    fn encoding_is_compact() {
        let action = Action::ConfirmSeries {
            student_id: 42,
            start: dt("2026-11-03 17:00"),
            weeks: 8,
            skip_taken: true,
        };
        assert_eq!(action.to_string(), "ok:42:202611031700:8:1");
        assert_eq!(Action::Abort.to_string(), "x");
    }

    fn rejected(data: &str) -> ParseActionError {
        data.parse::<Action>()
            .expect_err(&format!("строка {data:?} не должна разбираться"))
    }

    #[test]
    fn unknown_prefix_is_rejected() {
        assert_eq!(rejected(""), ParseActionError::UnknownPrefix);
        assert_eq!(rejected("zz:1"), ParseActionError::UnknownPrefix);
        assert_eq!(rejected("ST:1"), ParseActionError::UnknownPrefix);
        assert_eq!(rejected("урок:1"), ParseActionError::UnknownPrefix);
    }

    #[test]
    fn wrong_field_count_is_rejected() {
        assert_eq!(rejected("st"), ParseActionError::WrongFieldCount);
        assert_eq!(rejected("st:1:2"), ParseActionError::WrongFieldCount);
        assert_eq!(rejected("x:1"), ParseActionError::WrongFieldCount);
        assert_eq!(
            rejected("ok:42:202611031700:8"),
            ParseActionError::WrongFieldCount
        );
        assert_eq!(rejected("cl:7:1:"), ParseActionError::WrongFieldCount);
    }

    #[test]
    fn letters_instead_of_numbers_are_rejected() {
        assert_eq!(rejected("st:abc"), ParseActionError::BadNumber);
        assert_eq!(rejected("st:"), ParseActionError::BadNumber);
        assert_eq!(rejected("st:-"), ParseActionError::BadNumber);
        assert_eq!(rejected("st:+42"), ParseActionError::BadNumber);
        assert_eq!(rejected("st: 42"), ParseActionError::BadNumber);
        assert_eq!(
            rejected("rp:42:202611031700:x"),
            ParseActionError::BadNumber
        );
        // Число не влезает в i64 или в u32.
        assert_eq!(
            rejected("st:99999999999999999999"),
            ParseActionError::BadNumber
        );
        assert_eq!(
            rejected("rp:42:202611031700:-1"),
            ParseActionError::BadNumber
        );
    }

    #[test]
    fn impossible_dates_are_rejected() {
        assert_eq!(rejected("wk:20261332"), ParseActionError::BadDate);
        assert_eq!(rejected("wk:20270229"), ParseActionError::BadDate);
        assert_eq!(rejected("tm:42:202611032460"), ParseActionError::BadDate);
        assert_eq!(rejected("tm:42:2026-11-03"), ParseActionError::BadDate);
        // Лишние или недостающие цифры.
        assert_eq!(rejected("wk:202611020"), ParseActionError::BadDate);
        assert_eq!(rejected("tm:42:20261103170"), ParseActionError::BadDate);
    }

    #[test]
    fn flag_must_be_zero_or_one() {
        assert_eq!(rejected("cl:7:2"), ParseActionError::BadFlag);
        assert_eq!(rejected("cl:7:true"), ParseActionError::BadFlag);
        assert_eq!(rejected("ok:42:202611031700:8:"), ParseActionError::BadFlag);
    }
}
