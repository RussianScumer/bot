//! Данные inline-кнопок. Telegram ограничивает `callback_data` 64 байтами, поэтому
//! здесь только id, даты и числа: имена и прочий текст бот достаёт из базы при нажатии.
//!
//! Формат: короткий префикс варианта и поля через двоеточие, например `tm:42:202611031700`.
//! Дата пишется как `ГГГГММДД`, дата со временем как `ГГГГММДДЧЧММ` (секунды не хранятся),
//! повтор как число недель (1 — разово), флаги как 0 или 1, срок как `ДДЧЧММ`
//! (`DayTime`), отсутствующее число как пустое поле.
//!
//! Эти строки присылает клиент, и подделать их несложно. Разобранный `Action` — просьба,
//! а не приказ: обработчик проверяет, кто нажал, что урок существует и что время свободно.

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use std::fmt;
use std::str::FromStr;

/// Лимит Telegram на `callback_data`.
pub const MAX_CALLBACK_BYTES: usize = 64;

const DATE: &str = "%Y%m%d";
const DATE_TIME: &str = "%Y%m%d%H%M";
const CLOCK: &str = "%H%M";

/// Момент без месяца и года: день месяца и время суток. Для срока в несколько минут
/// этого хватает, а в кнопке он занимает 6 байт вместо 12.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayTime {
    /// 1..=31.
    pub day: u32,
    pub time: NaiveTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Запись урока: показать список учеников, первый экран `/add`.
    AddLesson,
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
    /// Карточка урока.
    OpenLesson { lesson_id: i64 },
    /// Спросить «точно отменить?»; `whole_series` — как у `CancelLesson`.
    AskCancel { lesson_id: i64, whole_series: bool },
    /// Отменить урок; `whole_series` — вместе со всеми следующими уроками серии.
    CancelLesson { lesson_id: i64, whole_series: bool },
    /// Перенос: начало. У урока серии спросить «только этот или этот и следующие».
    MoveLesson { lesson_id: i64 },
    /// Перенос: выбор дня. `whole_series` — вместе со всеми следующими уроками серии.
    MovePickDay { lesson_id: i64, whole_series: bool },
    /// Перенос: выбран день, выбор времени.
    MovePickTime {
        lesson_id: i64,
        whole_series: bool,
        date: NaiveDate,
    },
    /// Перенос: выбрано новое начало урока, экран подтверждения.
    MoveConfirm {
        lesson_id: i64,
        whole_series: bool,
        start: NaiveDateTime,
    },
    /// Перенести; `skip_taken` — уроки серии, чьё новое время занято, оставить на месте.
    Reschedule {
        lesson_id: i64,
        whole_series: bool,
        start: NaiveDateTime,
        skip_taken: bool,
    },
    /// Вернуть урок на прежнее время `back_to`; кнопка действует до `until`.
    ///
    /// `series_id` — серия, из которой урок вышел, когда его переносили отдельно:
    /// туда он и вернётся. `None` — урок переносили вместе с серией (тогда он в ней
    /// и остался, и назад едут все её следующие уроки) или он разовый.
    UndoMove {
        lesson_id: i64,
        back_to: NaiveDateTime,
        until: DayTime,
        series_id: Option<i64>,
    },
    /// Показать неделю, начинающуюся с `monday`.
    Week { monday: NaiveDate },
    /// Ученик сообщает, что не сможет прийти на урок.
    CantCome { lesson_id: i64 },
    /// Материалы: следующие сообщения репетитора прикрепляются к уроку.
    AttachMaterials { lesson_id: i64 },
    /// Материалы: закончить прикреплять, вернуться к карточке урока.
    MaterialsDone { lesson_id: i64 },
    /// Материалы: удалить все материалы урока.
    ClearMaterials { lesson_id: i64 },
    /// Материалы: прислать их сейчас нажавшему (репетитору или ученику урока).
    ShowMaterials { lesson_id: i64 },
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
            Action::AddLesson => write!(f, "ad"),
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
            Action::OpenLesson { lesson_id } => write!(f, "ls:{lesson_id}"),
            Action::AskCancel {
                lesson_id,
                whole_series,
            } => write!(f, "ca:{lesson_id}:{}", u8::from(whole_series)),
            Action::CancelLesson {
                lesson_id,
                whole_series,
            } => write!(f, "cl:{lesson_id}:{}", u8::from(whole_series)),
            Action::MoveLesson { lesson_id } => write!(f, "mo:{lesson_id}"),
            Action::MovePickDay {
                lesson_id,
                whole_series,
            } => write!(f, "md:{lesson_id}:{}", u8::from(whole_series)),
            Action::MovePickTime {
                lesson_id,
                whole_series,
                date,
            } => write!(
                f,
                "mt:{lesson_id}:{}:{}",
                u8::from(whole_series),
                date.format(DATE)
            ),
            Action::MoveConfirm {
                lesson_id,
                whole_series,
                start,
            } => write!(
                f,
                "mc:{lesson_id}:{}:{}",
                u8::from(whole_series),
                start.format(DATE_TIME)
            ),
            Action::Reschedule {
                lesson_id,
                whole_series,
                start,
                skip_taken,
            } => write!(
                f,
                "mv:{lesson_id}:{}:{}:{}",
                u8::from(whole_series),
                start.format(DATE_TIME),
                u8::from(skip_taken)
            ),
            Action::Week { monday } => write!(f, "wk:{}", monday.format(DATE)),
            Action::UndoMove {
                lesson_id,
                back_to,
                until,
                series_id,
            } => write!(
                f,
                "un:{lesson_id}:{}:{:02}{}:{}",
                back_to.format(DATE_TIME),
                until.day,
                until.time.format(CLOCK),
                series_id.map(|id| id.to_string()).unwrap_or_default()
            ),
            Action::CantCome { lesson_id } => write!(f, "nc:{lesson_id}"),
            Action::AttachMaterials { lesson_id } => write!(f, "am:{lesson_id}"),
            Action::MaterialsDone { lesson_id } => write!(f, "mf:{lesson_id}"),
            Action::ClearMaterials { lesson_id } => write!(f, "mz:{lesson_id}"),
            Action::ShowMaterials { lesson_id } => write!(f, "mw:{lesson_id}"),
            Action::Abort => write!(f, "x"),
        }
    }
}

impl FromStr for Action {
    type Err = ParseActionError;

    fn from_str(s: &str) -> Result<Action, ParseActionError> {
        let parts: Vec<&str> = s.split(':').collect();
        let action = match parts.as_slice() {
            ["ad"] => Action::AddLesson,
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
            ["ls", id] => Action::OpenLesson {
                lesson_id: number(id)?,
            },
            ["ca", id, whole] => Action::AskCancel {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
            },
            ["cl", id, whole] => Action::CancelLesson {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
            },
            ["mo", id] => Action::MoveLesson {
                lesson_id: number(id)?,
            },
            ["md", id, whole] => Action::MovePickDay {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
            },
            ["mt", id, whole, date] => Action::MovePickTime {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
                date: day(date)?,
            },
            ["mc", id, whole, start] => Action::MoveConfirm {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
                start: moment(start)?,
            },
            ["mv", id, whole, start, skip] => Action::Reschedule {
                lesson_id: number(id)?,
                whole_series: flag(whole)?,
                start: moment(start)?,
                skip_taken: flag(skip)?,
            },
            ["wk", monday] => Action::Week {
                monday: day(monday)?,
            },
            ["un", id, back_to, until, series] => Action::UndoMove {
                lesson_id: number(id)?,
                back_to: moment(back_to)?,
                until: day_time(until)?,
                series_id: match *series {
                    "" => None,
                    series => Some(number(series)?),
                },
            },
            ["nc", id] => Action::CantCome {
                lesson_id: number(id)?,
            },
            ["am", id] => Action::AttachMaterials {
                lesson_id: number(id)?,
            },
            ["mf", id] => Action::MaterialsDone {
                lesson_id: number(id)?,
            },
            ["mz", id] => Action::ClearMaterials {
                lesson_id: number(id)?,
            },
            ["mw", id] => Action::ShowMaterials {
                lesson_id: number(id)?,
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
const PREFIXES: [&str; 22] = [
    "ad", "st", "dy", "tm", "rp", "ok", "ls", "ca", "cl", "mo", "md", "mt", "mc", "mv", "un", "wk",
    "nc", "am", "mf", "mz", "mw", "x",
];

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

/// День месяца и время `ДДЧЧММ`.
fn day_time(s: &str) -> Result<DayTime, ParseActionError> {
    let (Some(day), Some(time)) = (s.get(..2), s.get(2..)) else {
        return Err(ParseActionError::BadDate);
    };
    let day: u32 = number(day).map_err(|_| ParseActionError::BadDate)?;
    if s.len() != 6 || !(1..=31).contains(&day) {
        return Err(ParseActionError::BadDate);
    }
    let time = NaiveTime::parse_from_str(time, CLOCK).map_err(|_| ParseActionError::BadDate)?;
    Ok(DayTime { day, time })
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
            Action::AddLesson,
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
            Action::OpenLesson { lesson_id: 7 },
            Action::AskCancel {
                lesson_id: 7,
                whole_series: true,
            },
            Action::CancelLesson {
                lesson_id: 7,
                whole_series: false,
            },
            Action::CancelLesson {
                lesson_id: 7,
                whole_series: true,
            },
            Action::MoveLesson { lesson_id: 7 },
            Action::MovePickDay {
                lesson_id: 7,
                whole_series: true,
            },
            Action::MovePickTime {
                lesson_id: 7,
                whole_series: false,
                date: date("2026-11-04"),
            },
            Action::MoveConfirm {
                lesson_id: 7,
                whole_series: true,
                start: dt("2026-11-04 18:00"),
            },
            Action::Reschedule {
                lesson_id: 7,
                whole_series: false,
                start: dt("2026-12-31 23:59"),
                skip_taken: true,
            },
            Action::Week {
                monday: date("2026-11-02"),
            },
            Action::CantCome { lesson_id: 7 },
            Action::AttachMaterials { lesson_id: 7 },
            Action::MaterialsDone { lesson_id: 7 },
            Action::ClearMaterials { lesson_id: 7 },
            Action::ShowMaterials {
                lesson_id: i64::MIN,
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
            Action::Reschedule {
                lesson_id: i64::MIN,
                whole_series: true,
                start,
                skip_taken: true,
            },
            Action::UndoMove {
                lesson_id: 7,
                back_to: start,
                until: DayTime {
                    day: 4,
                    time: NaiveTime::from_hms_opt(0, 5, 0).unwrap(),
                },
                series_id: None,
            },
            // Самая длинная строка из всех: ровно 64 байта.
            Action::UndoMove {
                lesson_id: i64::MIN,
                back_to: start,
                until: DayTime {
                    day: 31,
                    time: NaiveTime::from_hms_opt(23, 59, 0).unwrap(),
                },
                series_id: Some(i64::MIN),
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
        assert_eq!(rejected("ad:1"), ParseActionError::WrongFieldCount);
        assert_eq!(rejected("am"), ParseActionError::WrongFieldCount);
        assert_eq!(
            rejected("ok:42:202611031700:8"),
            ParseActionError::WrongFieldCount
        );
        assert_eq!(rejected("cl:7:1:"), ParseActionError::WrongFieldCount);
        assert_eq!(
            rejected("mv:7:202611031700"),
            ParseActionError::WrongFieldCount
        );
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
        assert_eq!(
            rejected("un:7:202611031700:032460:"),
            ParseActionError::BadDate
        );
        assert_eq!(
            rejected("un:7:202611031700:000905:"),
            ParseActionError::BadDate
        );
        assert_eq!(
            rejected("un:7:202611031700:320905:"),
            ParseActionError::BadDate
        );
        assert_eq!(
            rejected("un:7:202611031700:30905:"),
            ParseActionError::BadDate
        );
        assert_eq!(
            rejected("un:7:202611031700:+30905:"),
            ParseActionError::BadDate
        );
    }

    #[test]
    fn flag_must_be_zero_or_one() {
        assert_eq!(rejected("cl:7:2"), ParseActionError::BadFlag);
        assert_eq!(rejected("cl:7:true"), ParseActionError::BadFlag);
        assert_eq!(rejected("ok:42:202611031700:8:"), ParseActionError::BadFlag);
        assert_eq!(rejected("md:7:yes"), ParseActionError::BadFlag);
    }
}
