//! Данные inline-кнопок. Telegram ограничивает `callback_data` 64 байтами, поэтому
//! здесь только id, даты и числа: имена и прочий текст бот достаёт из базы при нажатии.
//!
//! Формат: короткий префикс варианта и поля через двоеточие, например `tm:42:202611031700`.
//! Дата пишется как `ГГГГММДД`, дата со временем как `ГГГГММДДЧЧММ` (секунды не хранятся),
//! повтор как число недель (1 — разово), флаги как 0 или 1, срок как `ДДЧЧММ`
//! (`DayTime`), отсутствующее число как пустое поле. Кому урок, пишется как id ученика (`12`)
//! или `g` и id группы (`g12`).
//!
//! Эти строки присылает клиент, и подделать их несложно. Разобранный `Action` — просьба,
//! а не приказ: обработчик проверяет, кто нажал, что урок существует и что время свободно.

use crate::models::{Attendance, Who};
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
    /// Запись урока: выбран ученик или группа.
    PickStudent { who: Who },
    /// Запись урока: выбран день.
    PickDay { who: Who, date: NaiveDate },
    /// Запись урока: выбрано время начала.
    PickTime { who: Who, start: NaiveDateTime },
    /// Запись урока: выбрано число недель, 1 — разовый урок.
    PickRepeat {
        who: Who,
        start: NaiveDateTime,
        weeks: u32,
    },
    /// Создать серию; `skip_taken` — пропустить занятые даты вместо отказа.
    ConfirmSeries {
        who: Who,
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
    /// Длительность: экран ввода минут сообщением.
    LessonDuration { lesson_id: i64 },
    /// Сохранить длительность; `whole_series` — вместе со всеми следующими уроками серии.
    SaveDuration {
        lesson_id: i64,
        minutes: u64,
        whole_series: bool,
    },
    /// Обмен: выбрано время чужого урока, экран подтверждения обмена.
    SwapConfirm {
        lesson_id: i64,
        start: NaiveDateTime,
    },
    /// Поменяться местами с уроком, который стоит на `start`.
    DoSwap {
        lesson_id: i64,
        start: NaiveDateTime,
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
    /// Материалы или ссылка: закончить любой черновик, вернуться к карточке урока.
    MaterialsDone { lesson_id: i64 },
    /// Материалы: удалить все материалы урока.
    ClearMaterials { lesson_id: i64 },
    /// Материалы: прислать их сейчас нажавшему (репетитору или ученику урока).
    ShowMaterials { lesson_id: i64 },
    /// ДЗ: следующие сообщения репетитора становятся заданием к уроку.
    AttachHomework { lesson_id: i64 },
    /// ДЗ на доске: следующие сообщения репетитора становятся описанием задания.
    AttachBoardHomework { lesson_id: i64 },
    /// ДЗ на доске: закрыть черновик этого урока и вернуться к карточке урока.
    CancelBoardHomework { lesson_id: i64 },
    /// ДЗ: закончить черновик задания, разослать ученикам, вернуться к карточке урока.
    HomeworkDone { lesson_id: i64 },
    /// ДЗ: удалить задание урока.
    ClearHomework { lesson_id: i64 },
    /// ДЗ: прислать задание нажавшему (репетитору или ученику урока).
    ShowHomework { lesson_id: i64 },
    /// Сдача: следующие сообщения ученика становятся его работой к уроку.
    BeginSubmission { lesson_id: i64 },
    /// Ученик отмечает сдачу задания на доске.
    BoardSubmitted { lesson_id: i64 },
    /// Сдача: закончить черновик, уведомить репетитора.
    SubmissionDone { lesson_id: i64 },
    /// Работы: прислать нажавшему (репетитору все, ученику его).
    ShowWorks { lesson_id: i64 },
    /// ДЗ: срок — выбор дня («⏰ Срок»).
    HomeworkDue { lesson_id: i64 },
    /// ДЗ: срок — выбран день, выбор времени.
    DuePickDay { lesson_id: i64, date: NaiveDate },
    /// ДЗ: срок — выбрано время, установить срок.
    DuePickTime { lesson_id: i64, start: NaiveDateTime },
    /// ДЗ: убрать срок («Убрать срок»).
    ClearHomeworkDue { lesson_id: i64 },
    /// Отметка посещаемости у прошедшего урока: `None` снимает отметку.
    SetAttendance {
        lesson_id: i64,
        mark: Option<Attendance>,
    },
    /// Ссылка на трансляцию: следующее сообщение репетитора станет ссылкой ученика или группы урока.
    StreamLink { lesson_id: i64 },
    /// Ссылка на трансляцию: удалить ссылку ученика или группы урока.
    ClearStreamLink { lesson_id: i64 },
    /// Ссылка на доску: следующее сообщение репетитора станет ссылкой ученика или группы урока.
    BoardLink { lesson_id: i64 },
    /// Ссылка на доску: удалить ссылку ученика или группы урока.
    ClearBoardLink { lesson_id: i64 },
    /// Группа: состав с галочками.
    GroupMembers { group_id: i64 },
    /// Группа: добавить ученика или убрать его из группы.
    ToggleMember { group_id: i64, student_id: i64 },
    /// Бросить текущий диалог.
    Abort,
    /// Регистрация кабинета: CTA и шаги мастера. `revision` — одноразовая
    /// ревизия попытки; у кнопки начала её ещё нет.
    Signup {
        step: SignupStep,
        revision: Option<u64>,
    },
}

/// Шаг мастера регистрации. В строке — одна буква и, для города, индекс.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignupStep {
    Start,
    KeepName,
    Zone(u8),
    KeepZone,
    Confirm,
    Cancel,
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

/// Кодировка для `callback_data`: `12` — ученик, `g12` — группа.
impl fmt::Display for Who {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Who::Student(id) => write!(f, "{id}"),
            Who::Group(id) => write!(f, "g{id}"),
        }
    }
}

/// Обратно к `Display`. Голое число — ученик: так записаны кнопки до групп.
impl FromStr for Who {
    type Err = ParseActionError;

    fn from_str(s: &str) -> Result<Who, ParseActionError> {
        match s.strip_prefix('g') {
            Some(id) => Ok(Who::Group(number(id)?)),
            None => Ok(Who::Student(number(s)?)),
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Action::AddLesson => write!(f, "ad"),
            Action::PickStudent { who } => write!(f, "st:{who}"),
            Action::PickDay { who, date } => {
                write!(f, "dy:{who}:{}", date.format(DATE))
            }
            Action::PickTime { who, start } => {
                write!(f, "tm:{who}:{}", start.format(DATE_TIME))
            }
            Action::PickRepeat { who, start, weeks } => {
                write!(f, "rp:{who}:{}:{weeks}", start.format(DATE_TIME))
            }
            Action::ConfirmSeries {
                who,
                start,
                weeks,
                skip_taken,
            } => write!(
                f,
                "ok:{who}:{}:{weeks}:{}",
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
            Action::LessonDuration { lesson_id } => write!(f, "du:{lesson_id}"),
            Action::SaveDuration {
                lesson_id,
                minutes,
                whole_series,
            } => write!(f, "ds:{lesson_id}:{minutes}:{}", u8::from(whole_series)),
            Action::SwapConfirm { lesson_id, start } => {
                write!(f, "sc:{lesson_id}:{}", start.format(DATE_TIME))
            }
            Action::DoSwap { lesson_id, start } => {
                write!(f, "sw:{lesson_id}:{}", start.format(DATE_TIME))
            }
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
            Action::AttachHomework { lesson_id } => write!(f, "hw:{lesson_id}"),
            Action::AttachBoardHomework { lesson_id } => write!(f, "bw:{lesson_id}"),
            Action::CancelBoardHomework { lesson_id } => write!(f, "bc:{lesson_id}"),
            Action::HomeworkDone { lesson_id } => write!(f, "hf:{lesson_id}"),
            Action::ClearHomework { lesson_id } => write!(f, "hz:{lesson_id}"),
            Action::ShowHomework { lesson_id } => write!(f, "ho:{lesson_id}"),
            Action::BeginSubmission { lesson_id } => write!(f, "hb:{lesson_id}"),
            Action::BoardSubmitted { lesson_id } => write!(f, "bs:{lesson_id}"),
            Action::SubmissionDone { lesson_id } => write!(f, "hd:{lesson_id}"),
            Action::ShowWorks { lesson_id } => write!(f, "hr:{lesson_id}"),
            Action::HomeworkDue { lesson_id } => write!(f, "hu:{lesson_id}"),
            Action::DuePickDay { lesson_id, date } => {
                write!(f, "ud:{lesson_id}:{}", date.format(DATE))
            }
            Action::DuePickTime { lesson_id, start } => {
                write!(f, "ut:{lesson_id}:{}", start.format(DATE_TIME))
            }
            Action::ClearHomeworkDue { lesson_id } => write!(f, "ux:{lesson_id}"),
            Action::StreamLink { lesson_id } => write!(f, "sl:{lesson_id}"),
            Action::ClearStreamLink { lesson_id } => write!(f, "sx:{lesson_id}"),
            Action::BoardLink { lesson_id } => write!(f, "bl:{lesson_id}"),
            Action::ClearBoardLink { lesson_id } => write!(f, "bx:{lesson_id}"),
            Action::GroupMembers { group_id } => write!(f, "gm:{group_id}"),
            Action::ToggleMember {
                group_id,
                student_id,
            } => write!(f, "tg:{group_id}:{student_id}"),
            Action::SetAttendance { lesson_id, mark } => {
                let mark = match mark {
                    Some(Attendance::Attended) => "attended",
                    Some(Attendance::Absent) => "absent",
                    None => "",
                };
                write!(f, "at:{lesson_id}:{mark}")
            }
            Action::Abort => write!(f, "x"),
            Action::Signup {
                step: SignupStep::Start,
                ..
            } => write!(f, "rg:s"),
            Action::Signup {
                step: SignupStep::Zone(index),
                revision: Some(revision),
            } => write!(f, "rg:z:{index}:{revision:016x}"),
            Action::Signup {
                step: SignupStep::Zone(index),
                revision: None,
            } => write!(f, "rg:z:{index}"),
            Action::Signup { step, revision } => {
                let letter = match step {
                    SignupStep::Start => unreachable!("начало разобрано выше"),
                    SignupStep::KeepName => "n",
                    SignupStep::Zone(_) => unreachable!("город разобран выше"),
                    SignupStep::KeepZone => "k",
                    SignupStep::Confirm => "c",
                    SignupStep::Cancel => "x",
                };
                match revision {
                    Some(revision) => write!(f, "rg:{letter}:{revision:016x}"),
                    None => write!(f, "rg:{letter}"),
                }
            }
        }
    }
}

impl FromStr for Action {
    type Err = ParseActionError;

    fn from_str(s: &str) -> Result<Action, ParseActionError> {
        let parts: Vec<&str> = s.split(':').collect();
        let action = match parts.as_slice() {
            ["ad"] => Action::AddLesson,
            ["st", id] => Action::PickStudent { who: id.parse()? },
            ["dy", id, date] => Action::PickDay {
                who: id.parse()?,
                date: day(date)?,
            },
            ["tm", id, start] => Action::PickTime {
                who: id.parse()?,
                start: moment(start)?,
            },
            ["rp", id, start, weeks] => Action::PickRepeat {
                who: id.parse()?,
                start: moment(start)?,
                weeks: number(weeks)?,
            },
            ["ok", id, start, weeks, skip] => Action::ConfirmSeries {
                who: id.parse()?,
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
            ["du", id] => Action::LessonDuration {
                lesson_id: number(id)?,
            },
            ["ds", id, minutes, whole] => Action::SaveDuration {
                lesson_id: number(id)?,
                minutes: number(minutes)?,
                whole_series: flag(whole)?,
            },
            ["sc", id, start] => Action::SwapConfirm {
                lesson_id: number(id)?,
                start: moment(start)?,
            },
            ["sw", id, start] => Action::DoSwap {
                lesson_id: number(id)?,
                start: moment(start)?,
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
            ["hw", id] => Action::AttachHomework {
                lesson_id: number(id)?,
            },
            ["bw", id] => Action::AttachBoardHomework {
                lesson_id: number(id)?,
            },
            ["bc", id] => Action::CancelBoardHomework {
                lesson_id: number(id)?,
            },
            ["hf", id] => Action::HomeworkDone {
                lesson_id: number(id)?,
            },
            ["hz", id] => Action::ClearHomework {
                lesson_id: number(id)?,
            },
            ["ho", id] => Action::ShowHomework {
                lesson_id: number(id)?,
            },
            ["hb", id] => Action::BeginSubmission {
                lesson_id: number(id)?,
            },
            ["bs", id] => Action::BoardSubmitted {
                lesson_id: number(id)?,
            },
            ["hd", id] => Action::SubmissionDone {
                lesson_id: number(id)?,
            },
            ["hr", id] => Action::ShowWorks {
                lesson_id: number(id)?,
            },
            ["hu", id] => Action::HomeworkDue {
                lesson_id: number(id)?,
            },
            ["ud", id, date] => Action::DuePickDay {
                lesson_id: number(id)?,
                date: day(date)?,
            },
            ["ut", id, start] => Action::DuePickTime {
                lesson_id: number(id)?,
                start: moment(start)?,
            },
            ["ux", id] => Action::ClearHomeworkDue {
                lesson_id: number(id)?,
            },
            ["sl", id] => Action::StreamLink {
                lesson_id: number(id)?,
            },
            ["sx", id] => Action::ClearStreamLink {
                lesson_id: number(id)?,
            },
            ["bl", id] => Action::BoardLink {
                lesson_id: number(id)?,
            },
            ["bx", id] => Action::ClearBoardLink {
                lesson_id: number(id)?,
            },
            ["gm", id] => Action::GroupMembers {
                group_id: number(id)?,
            },
            ["tg", group, student] => Action::ToggleMember {
                group_id: number(group)?,
                student_id: number(student)?,
            },
            ["at", id, mark] => Action::SetAttendance {
                lesson_id: number(id)?,
                mark: match *mark {
                    "" => None,
                    "attended" => Some(Attendance::Attended),
                    "absent" => Some(Attendance::Absent),
                    _ => return Err(ParseActionError::BadFlag),
                },
            },
            ["x"] => Action::Abort,
            ["rg", "s"] => Action::Signup {
                step: SignupStep::Start,
                revision: None,
            },
            ["rg", "s", ..] => return Err(ParseActionError::WrongFieldCount),
            ["rg", "z", index] => Action::Signup {
                step: SignupStep::Zone(number(index)?),
                revision: None,
            },
            ["rg", "z", index, revision] => Action::Signup {
                step: SignupStep::Zone(number(index)?),
                revision: Some(signup_revision(revision)?),
            },
            ["rg", letter] => Action::Signup {
                step: signup_step(letter)?,
                revision: None,
            },
            ["rg", letter, revision] => Action::Signup {
                step: signup_step(letter)?,
                revision: Some(signup_revision(revision)?),
            },
            [prefix, ..] if PREFIXES.contains(prefix) => {
                return Err(ParseActionError::WrongFieldCount);
            }
            _ => return Err(ParseActionError::UnknownPrefix),
        };
        Ok(action)
    }
}

/// Префиксы всех вариантов: отличают лишние или недостающие поля от чужого префикса.
const PREFIXES: [&str; 44] = [
    "ad", "st", "dy", "tm", "rp", "ok", "ls", "ca", "cl", "mo", "md", "mt", "mc", "mv", "sc", "sw",
    "un", "wk", "nc", "am", "mf", "mz", "mw", "hw", "hf", "hz", "ho", "hb", "hd", "hr", "sl", "sx",
    "gm", "tg", "x", "at", "hu", "ud", "ut", "ux", "du", "ds", "bc", "rg",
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

/// Шаг мастера по букве `callback_data`; `z` разбирается отдельно из-за индекса.
fn signup_step(letter: &str) -> Result<SignupStep, ParseActionError> {
    match letter {
        "n" => Ok(SignupStep::KeepName),
        "k" => Ok(SignupStep::KeepZone),
        "c" => Ok(SignupStep::Confirm),
        "x" => Ok(SignupStep::Cancel),
        _ => Err(ParseActionError::BadFlag),
    }
}

/// Ревизия попытки — ровно 16 hex-цифр: у старой кнопки поля нет, и она не подходит.
fn signup_revision(s: &str) -> Result<u64, ParseActionError> {
    if s.len() != 16 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ParseActionError::BadNumber);
    }
    u64::from_str_radix(s, 16).map_err(|_| ParseActionError::BadNumber)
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
            Action::PickStudent {
                who: Who::Student(42),
            },
            Action::PickDay {
                who: Who::Student(42),
                date: date("2026-11-03"),
            },
            Action::PickTime {
                who: Who::Student(42),
                start,
            },
            Action::PickRepeat {
                who: Who::Student(42),
                start,
                weeks: 1,
            },
            Action::ConfirmSeries {
                who: Who::Student(42),
                start,
                weeks: 8,
                skip_taken: true,
            },
            Action::ConfirmSeries {
                who: Who::Student(42),
                start: dt("2027-01-05 09:05"),
                weeks: 8,
                skip_taken: false,
            },
            Action::PickStudent {
                who: Who::Group(12),
            },
            Action::PickDay {
                who: Who::Group(12),
                date: date("2026-11-03"),
            },
            Action::PickTime {
                who: Who::Group(12),
                start,
            },
            Action::PickRepeat {
                who: Who::Group(12),
                start,
                weeks: 4,
            },
            Action::ConfirmSeries {
                who: Who::Group(i64::MIN),
                start,
                weeks: u32::MAX,
                skip_taken: true,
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
            Action::LessonDuration { lesson_id: 7 },
            Action::SaveDuration {
                lesson_id: 7,
                minutes: 90,
                whole_series: false,
            },
            Action::SaveDuration {
                lesson_id: 7,
                minutes: 90,
                whole_series: true,
            },
            Action::LessonDuration {
                lesson_id: i64::MIN,
            },
            Action::SaveDuration {
                lesson_id: i64::MIN,
                minutes: u64::MAX,
                whole_series: true,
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
            Action::AttachHomework { lesson_id: 7 },
            Action::AttachBoardHomework { lesson_id: 7 },
            Action::CancelBoardHomework { lesson_id: 7 },
            Action::HomeworkDone { lesson_id: 7 },
            Action::ClearHomework { lesson_id: 7 },
            Action::ShowHomework { lesson_id: 7 },
            Action::BeginSubmission { lesson_id: 7 },
            Action::BoardSubmitted { lesson_id: 7 },
            Action::SubmissionDone { lesson_id: 7 },
            Action::ShowWorks { lesson_id: 7 },
            Action::HomeworkDue { lesson_id: 7 },
            Action::DuePickDay {
                lesson_id: 7,
                date: date("2026-12-10"),
            },
            Action::DuePickTime {
                lesson_id: 7,
                start: dt("2026-12-10 18:00"),
            },
            Action::ClearHomeworkDue { lesson_id: 7 },
            Action::SetAttendance {
                lesson_id: 7,
                mark: Some(Attendance::Attended),
            },
            Action::SetAttendance {
                lesson_id: 7,
                mark: Some(Attendance::Absent),
            },
            Action::SetAttendance {
                lesson_id: 7,
                mark: None,
            },
            Action::SetAttendance {
                lesson_id: i64::MIN,
                mark: Some(Attendance::Attended),
            },
            Action::SetAttendance {
                lesson_id: i64::MAX,
                mark: Some(Attendance::Absent),
            },
            Action::GroupMembers { group_id: 12 },
            Action::ToggleMember {
                group_id: 12,
                student_id: 42,
            },
            Action::Abort,
            // Самая длинная строка: максимальные по длине числа.
            Action::ConfirmSeries {
                who: Who::Student(i64::MIN),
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
            Action::SwapConfirm {
                lesson_id: i64::MIN,
                start,
            },
            Action::DoSwap {
                lesson_id: i64::MIN,
                start,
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
            Action::StreamLink {
                lesson_id: i64::MIN,
            },
            Action::ClearStreamLink {
                lesson_id: i64::MIN,
            },
            Action::BoardLink {
                lesson_id: i64::MIN,
            },
            Action::ClearBoardLink {
                lesson_id: i64::MIN,
            },
            Action::GroupMembers { group_id: i64::MIN },
            Action::ToggleMember {
                group_id: i64::MIN,
                student_id: i64::MIN,
            },
            Action::ShowHomework {
                lesson_id: i64::MIN,
            },
            Action::ShowWorks {
                lesson_id: i64::MIN,
            },
            Action::HomeworkDue { lesson_id: i64::MIN },
            Action::HomeworkDue { lesson_id: i64::MAX },
            Action::DuePickDay {
                lesson_id: i64::MIN,
                date: date("2026-12-31"),
            },
            Action::DuePickDay {
                lesson_id: i64::MAX,
                date: date("2026-12-31"),
            },
            Action::DuePickTime {
                lesson_id: i64::MIN,
                start: dt("2026-12-31 23:59"),
            },
            Action::DuePickTime {
                lesson_id: i64::MAX,
                start: dt("2026-12-31 23:59"),
            },
            Action::ClearHomeworkDue { lesson_id: i64::MIN },
            Action::ClearHomeworkDue { lesson_id: i64::MAX },
            Action::Signup {
                step: SignupStep::Start,
                revision: None,
            },
            Action::Signup {
                step: SignupStep::KeepName,
                revision: Some(0x2a),
            },
            Action::Signup {
                step: SignupStep::Zone(0),
                revision: Some(0x2a),
            },
            Action::Signup {
                step: SignupStep::Zone(u8::MAX),
                revision: Some(0x2a),
            },
            Action::Signup {
                step: SignupStep::KeepZone,
                revision: Some(0x2a),
            },
            Action::Signup {
                step: SignupStep::Confirm,
                revision: Some(0x2a),
            },
            Action::Signup {
                step: SignupStep::Cancel,
                revision: Some(0x2a),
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
            who: Who::Student(42),
            start: dt("2026-11-03 17:00"),
            weeks: 8,
            skip_taken: true,
        };
        assert_eq!(action.to_string(), "ok:42:202611031700:8:1");
        assert_eq!(Action::Abort.to_string(), "x");
        assert_eq!(
            Action::Signup {
                step: SignupStep::Zone(3),
                revision: Some(0x2a),
            }
            .to_string(),
            "rg:z:3:000000000000002a"
        );
        assert_eq!(
            "rg:z:3".parse::<Action>(),
            Ok(Action::Signup {
                step: SignupStep::Zone(3),
                revision: None,
            })
        );
        assert_eq!(
            "rg:n:000000000000002a".parse::<Action>(),
            Ok(Action::Signup {
                step: SignupStep::KeepName,
                revision: Some(0x2a),
            })
        );
        assert_eq!(
            Action::PickStudent {
                who: Who::Group(12)
            }
            .to_string(),
            "st:g12"
        );
        assert_eq!(
            Action::SwapConfirm {
                lesson_id: 42,
                start: dt("2026-11-03 17:00")
            }
            .to_string(),
            "sc:42:202611031700"
        );
        assert_eq!(
            "sw:42:202611031700".parse::<Action>(),
            Ok(Action::DoSwap {
                lesson_id: 42,
                start: dt("2026-11-03 17:00")
            })
        );
        assert_eq!(Action::AttachHomework { lesson_id: 7 }.to_string(), "hw:7");
        assert_eq!(
            "ho:7".parse::<Action>(),
            Ok(Action::ShowHomework { lesson_id: 7 })
        );
        assert_eq!(Action::HomeworkDue { lesson_id: 7 }.to_string(), "hu:7");
        assert_eq!(
            Action::DuePickDay {
                lesson_id: 7,
                date: date("2026-12-10")
            }
            .to_string(),
            "ud:7:20261210"
        );
        assert_eq!(
            Action::DuePickTime {
                lesson_id: 7,
                start: dt("2026-12-10 18:00")
            }
            .to_string(),
            "ut:7:202612101800"
        );
        assert_eq!(Action::ClearHomeworkDue { lesson_id: 7 }.to_string(), "ux:7");
        assert_eq!(
            "ud:7:20261210".parse::<Action>(),
            Ok(Action::DuePickDay {
                lesson_id: 7,
                date: date("2026-12-10")
            })
        );
        assert_eq!(
            "ut:7:202612101800".parse::<Action>(),
            Ok(Action::DuePickTime {
                lesson_id: 7,
                start: dt("2026-12-10 18:00")
            })
        );
        assert_eq!(Action::LessonDuration { lesson_id: 7 }.to_string(), "du:7");
        assert_eq!(
            Action::SaveDuration {
                lesson_id: 7,
                minutes: 90,
                whole_series: true
            }
            .to_string(),
            "ds:7:90:1"
        );
        assert_eq!(
            "ds:7:90:0".parse::<Action>(),
            Ok(Action::SaveDuration {
                lesson_id: 7,
                minutes: 90,
                whole_series: false
            })
        );
    }

    #[test]
    fn who_round_trips() {
        assert_eq!(Who::Student(12).to_string(), "12");
        assert_eq!(Who::Group(12).to_string(), "g12");
        for who in [
            Who::Student(0),
            Who::Student(42),
            Who::Student(i64::MIN),
            Who::Group(0),
            Who::Group(12),
            Who::Group(i64::MAX),
            Who::Group(i64::MIN),
        ] {
            assert_eq!(who.to_string().parse::<Who>(), Ok(who));
        }
    }

    #[test]
    fn old_student_buttons_still_parse() {
        assert_eq!(
            "st:42".parse::<Action>(),
            Ok(Action::PickStudent {
                who: Who::Student(42)
            })
        );
        assert_eq!(
            "ok:42:202611031700:8:1".parse::<Action>(),
            Ok(Action::ConfirmSeries {
                who: Who::Student(42),
                start: dt("2026-11-03 17:00"),
                weeks: 8,
                skip_taken: true,
            })
        );
    }

    #[test]
    fn group_without_number_is_rejected() {
        for data in [
            "st:g",
            "st:G12",
            "st:gg12",
            "st:g+1",
            "st:g 1",
            "dy:g:20261103",
            "st:12g",
        ] {
            assert_eq!(rejected(data), ParseActionError::BadNumber, "{data}");
        }
    }

    #[test]
    fn group_actions_are_checked() {
        assert_eq!(Action::GroupMembers { group_id: 3 }.to_string(), "gm:3");
        assert_eq!(
            Action::ToggleMember {
                group_id: 3,
                student_id: 42
            }
            .to_string(),
            "tg:3:42"
        );
        for data in ["gm", "tg:3", "tg:3:42:1"] {
            assert_eq!(rejected(data), ParseActionError::WrongFieldCount, "{data}");
        }
        for data in ["gm:g3", "tg:3:x"] {
            assert_eq!(rejected(data), ParseActionError::BadNumber, "{data}");
        }
    }

    #[test]
    fn duration_actions_are_checked() {
        for data in ["du", "du:7:1", "ds", "ds:7", "ds:7:90", "ds:7:90:1:0"] {
            assert_eq!(rejected(data), ParseActionError::WrongFieldCount, "{data}");
        }
        for data in [
            "du:x",
            "ds:x:90:1",
            "ds:7:-1:1",
            "ds:7:+90:1",
            "ds:7: 90:1",
            "ds:7:90x:1",
            "ds:7:18446744073709551616:1",
        ] {
            assert_eq!(rejected(data), ParseActionError::BadNumber, "{data}");
        }
        for data in ["ds:7:90:2", "ds:7:90:true", "ds:7:90:"] {
            assert_eq!(rejected(data), ParseActionError::BadFlag, "{data}");
        }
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
        // Старая кнопка «Готово» экрана доски: действия больше нет, нажатие
        // разбирается как неизвестное и ничего не показывает.
        assert_eq!(rejected("bd:7"), ParseActionError::UnknownPrefix);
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
        assert_eq!(rejected("sw:1"), ParseActionError::WrongFieldCount);
        assert_eq!(rejected("sc:1:2:3"), ParseActionError::WrongFieldCount);
        assert_eq!(rejected("hw"), ParseActionError::WrongFieldCount);
        assert_eq!(rejected("hd:1:2"), ParseActionError::WrongFieldCount);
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
        assert_eq!(rejected("hr:abc"), ParseActionError::BadNumber);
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

    #[test]
    fn attendance_encoding() {
        assert_eq!(
            Action::SetAttendance {
                lesson_id: 7,
                mark: Some(Attendance::Attended)
            }
            .to_string(),
            "at:7:attended"
        );
        assert_eq!(
            Action::SetAttendance {
                lesson_id: 7,
                mark: Some(Attendance::Absent)
            }
            .to_string(),
            "at:7:absent"
        );
        assert_eq!(
            Action::SetAttendance {
                lesson_id: 7,
                mark: None
            }
            .to_string(),
            "at:7:"
        );
        assert_eq!(
            "at:7:".parse::<Action>(),
            Ok(Action::SetAttendance {
                lesson_id: 7,
                mark: None
            })
        );
    }

    #[test]
    fn attendance_garbage_is_rejected() {
        for data in ["at", "at:7", "at:7:attended:1"] {
            assert_eq!(rejected(data), ParseActionError::WrongFieldCount, "{data}");
        }
        for data in [
            "at:x:attended",
            "at::attended",
            "at:+7:attended",
            "at: 7:attended",
        ] {
            assert_eq!(rejected(data), ParseActionError::BadNumber, "{data}");
        }
        for data in ["at:7:yes", "at:7:Attended", "at:7:1", "at:7:attended "] {
            assert_eq!(rejected(data), ParseActionError::BadFlag, "{data}");
        }
    }

    #[test]
    fn signup_revision_is_exactly_sixteen_hex_digits() {
        // Старая кнопка без ревизии разбирается, но обработчик её отклонит.
        assert_eq!(
            "rg:c".parse::<Action>(),
            Ok(Action::Signup {
                step: SignupStep::Confirm,
                revision: None,
            })
        );
        assert_eq!(
            "rg:x:00000000000000ff".parse::<Action>(),
            Ok(Action::Signup {
                step: SignupStep::Cancel,
                revision: Some(0xff),
            })
        );
        for data in [
            "rg:n:2a",
            "rg:n:000000000000000",
            "rg:n:00000000000000000",
            "rg:n:00000000000000zz",
            "rg:z:3:2a",
        ] {
            assert_eq!(rejected(data), ParseActionError::BadNumber, "{data}");
        }
        // У начала ревизии нет: лишнее поле — не та кнопка.
        assert_eq!(
            rejected("rg:s:000000000000002a"),
            ParseActionError::WrongFieldCount
        );
    }

    #[test]
    fn homework_due_garbage_is_rejected() {
        for data in [
            "hu",
            "hu:7:1",
            "ud:7",
            "ud:7:20261210:1",
            "ut:7",
            "ut:7:202612101800:1",
            "ux",
            "ux:7:1",
        ] {
            assert_eq!(rejected(data), ParseActionError::WrongFieldCount, "{data}");
        }
        for data in [
            "hu:x",
            "hu:",
            "hu:+7",
            "hu: 7",
            "ud:x:20261210",
            "ut:x:202612101800",
            "ux:abc",
        ] {
            assert_eq!(rejected(data), ParseActionError::BadNumber, "{data}");
        }
        for data in [
            "ud:7:2026121",      // 7 цифр вместо 8
            "ud:7:202612100",    // 9 цифр
            "ud:7:20261332",     // месяц 13, день 32
            "ud:7:20270229",     // 2027 — не високосный
            "ut:7:2026121018",   // 10 цифр вместо 12
            "ut:7:20261210180",  // 11 цифр
            "ut:7:202612102460", // час 24, минута 60
            "ut:7:2026-12-10",   // разделители
        ] {
            assert_eq!(rejected(data), ParseActionError::BadDate, "{data}");
        }
    }
}
