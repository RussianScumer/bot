//! Логика, общая для бота и веб-приложения. Здесь нет экранов и кнопок: отказ
//! возвращается как `Refusal`, а его `text()` — то, что показывает бот.

pub mod booking;
pub mod duration;
pub mod homework;
pub mod lessons;
pub mod moving;
pub mod payments;
pub mod people;
pub mod swapping;
pub mod tests;

use crate::config::Config;
use crate::db::{Db, UtcInterval};
use crate::models::{Group, LessonDetails, LessonStatus, MaterialKind, Student, Who};
use crate::schedule::{self, Interval, busy_on};
use crate::storage;
use anyhow::Result;
use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, TimeZone, Utc};

/// Длительность должна быть целым числом минут больше нуля. HTTP 422.
pub const BAD_MINUTES: &str = "Длительность — целое число минут больше нуля";

/// Почему действие не выполнено. Это не сбой, а ответ пользователю.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Урока, ученика или группы нет (или они не его). Бот: экран «нет в списке». HTTP 404.
    NotFound(&'static str),
    /// Урок есть, но его нельзя менять: отменён, прошёл, уже перенесён. HTTP 409.
    Locked(&'static str),
    /// Запрос невозможен как есть: время прошло, серия длинная, перевод часов. HTTP 422.
    Invalid(String),
    /// Пока выбирали, время заняли. HTTP 409.
    Changed,
}

impl Refusal {
    /// Текст отказа, как его показывает бот.
    pub fn text(&self) -> String {
        match self {
            Refusal::NotFound(text) | Refusal::Locked(text) => text.to_string(),
            Refusal::Invalid(text) => text.clone(),
            Refusal::Changed => "Пока вы выбирали, часть времени заняли".to_string(),
        }
    }
}

pub fn now_utc(config: &Config) -> DateTime<Utc> {
    config.now().with_timezone(&Utc)
}

/// Почему урок нельзя отменить или перенести; `None` — можно.
pub fn locked(config: &Config, lesson: &LessonDetails) -> Option<&'static str> {
    if lesson.status == LessonStatus::Cancelled {
        Some("Урок отменён")
    } else if lesson.starts_at <= now_utc(config) {
        Some("Урок уже прошёл")
    } else {
        None
    }
}

/// Имя файла без пробелов по краям; пустое — «файл».
pub(crate) fn upload_filename(filename: &str) -> &str {
    let filename = filename.trim();
    if filename.is_empty() {
        "файл"
    } else {
        filename
    }
}

/// Вид материала по MIME: картинка — фото, остальное — документ.
pub(crate) fn kind_from_mime(mime: &str) -> MaterialKind {
    if mime.trim().to_ascii_lowercase().starts_with("image/") {
        MaterialKind::Photo
    } else {
        MaterialKind::Document
    }
}

/// Проверяет и сохраняет файл из браузера: разрешённый тип, размер, имя без
/// пробелов по краям (пустое — «файл»), вид по MIME (image/* — фото, иначе
/// документ). Общий шаг загрузок материалов, заданий и работ; возвращает
/// имя, вид и сохранённый файл.
pub(crate) async fn save_upload<'a>(
    config: &Config,
    filename: &'a str,
    mime: &str,
    bytes: &[u8],
) -> Result<Result<(&'a str, MaterialKind, storage::Stored), Refusal>> {
    if !storage::allowed_mime(mime) {
        return Ok(Err(Refusal::Invalid(storage::BAD_TYPE.into())));
    }
    if bytes.len() > storage::MAX_SIZE {
        return Ok(Err(Refusal::Invalid(storage::TOO_BIG.into())));
    }
    let filename = upload_filename(filename);
    let kind = kind_from_mime(mime);
    let stored = storage::save(&config.uploads_dir, bytes).await?;
    Ok(Ok((filename, kind, stored)))
}

/// Свободные и занятые начала уроков длиной `lesson_minutes` в день `day`.
/// Занятая половина — кандидаты, пересекающиеся с `busy`: на их времени стоит
/// чужой урок и возможен обмен.
pub(crate) fn day_slots_split(
    config: &Config,
    lesson_minutes: u64,
    day: NaiveDate,
    busy: &[Interval<NaiveDateTime>],
    now: NaiveDateTime,
) -> (Vec<NaiveTime>, Vec<Interval<NaiveTime>>) {
    if day < now.date() {
        return (Vec::new(), Vec::new());
    }
    let now = (day == now.date()).then(|| now.time());
    let behavior = config.behavior();
    schedule::slots_split(
        behavior.day_start,
        behavior.day_end,
        behavior.step_minutes,
        lesson_minutes,
        &busy_on(day, behavior.day_end, busy),
        now,
    )
}

/// Свободные начала уроков длиной `lesson_minutes` в день `day` по местному времени репетитора.
pub fn day_free_slots(
    config: &Config,
    lesson_minutes: u64,
    day: NaiveDate,
    busy: &[Interval<NaiveDateTime>],
    now: NaiveDateTime,
) -> Vec<NaiveTime> {
    day_slots_split(config, lesson_minutes, day, busy, now).0
}

/// Занятые интервалы между местными `from` и `to`, в местном времени.
async fn local_busy(
    config: &Config,
    db: &Db,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> Result<Vec<Interval<NaiveDateTime>>> {
    let busy = local_busy_lessons(config, db, from, to).await?;
    Ok(busy.into_iter().map(|(_, time)| time).collect())
}

/// Как `local_busy`, но вместе с id уроков.
pub async fn local_busy_lessons(
    config: &Config,
    db: &Db,
    from: NaiveDateTime,
    to: NaiveDateTime,
) -> Result<Vec<(i64, Interval<NaiveDateTime>)>> {
    // Границы местные, а база в UTC. Пояс сдвигает время меньше чем на сутки, поэтому
    // запас в день с каждой стороны покрывает любой пояс, а лишние уроки ничему не мешают.
    let busy = db
        .busy_lessons(
            from.and_utc() - TimeDelta::days(1),
            to.and_utc() + TimeDelta::days(1),
        )
        .await?;
    Ok(busy
        .into_iter()
        .map(|b| {
            let time = Interval::new(config.local(b.time.start), config.local(b.time.end));
            (b.lesson_id, time)
        })
        .collect())
}

/// Местный интервал в UTC; `None`, если такого местного времени не бывает.
pub fn to_utc(config: &Config, local: Interval<NaiveDateTime>) -> Option<UtcInterval> {
    let timezone = config.behavior().timezone;
    let utc = |at: NaiveDateTime| {
        let at = timezone.from_local_datetime(&at).earliest()?;
        Some(at.with_timezone(&Utc))
    };
    Some(Interval::new(utc(local.start)?, utc(local.end)?))
}

/// Подпись группы, как у её уроков.
pub fn group_title(name: &str) -> String {
    format!("👥 {name}")
}

/// Активные уроки недели с понедельника `monday` по местной дате начала, по времени начала.
pub async fn week_lessons(
    config: &Config,
    db: &Db,
    monday: NaiveDate,
) -> Result<Vec<LessonDetails>> {
    let next = monday + TimeDelta::weeks(1);
    let from = monday.and_time(NaiveTime::MIN);
    let to = next.and_time(NaiveTime::MIN);
    // Границы местные, а база в UTC: берём с запасом в день с каждой стороны,
    // как в `service::local_busy`, и отсекаем лишнее по местной дате.
    Ok(db
        .lessons_between(
            from.and_utc() - TimeDelta::days(1),
            to.and_utc() + TimeDelta::days(1),
        )
        .await?
        .into_iter()
        .filter(|l| (monday..next).contains(&config.local(l.starts_at).date()))
        .collect())
}

/// Имена активных участников группы по алфавиту: неактивные уроков не получают.
pub async fn member_names(db: &Db, group_id: i64) -> Result<Vec<String>> {
    let ids = db.group_member_ids(group_id).await?;
    Ok(db
        .active_students()
        .await?
        .into_iter()
        .filter(|s| ids.contains(&s.id))
        .map(|s| s.name)
        .collect())
}

/// Кого записывают: активного ученика или группу.
pub enum Target {
    Student(Student),
    Group(Group),
}

impl Target {
    /// Подпись на экранах: имя ученика или `👥 <группа>`.
    pub fn title(&self) -> String {
        match self {
            Target::Student(student) => student.name.clone(),
            Target::Group(group) => group_title(&group.name),
        }
    }

    /// Длительность занятия владельца в минутах: своё поле или глобальная длительность.
    pub fn lesson_minutes(&self, config: &Config) -> u64 {
        let own = match self {
            Target::Student(student) => student.lesson_minutes,
            Target::Group(group) => group.lesson_minutes,
        };
        // CHECK в базе гарантирует > 0 у заданного поля.
        own.unwrap_or(config.behavior().lesson_minutes as i64) as u64
    }
}

/// Ученик, если он есть и активен, или группа, если она есть.
pub async fn target(db: &Db, who: Who) -> Result<Option<Target>> {
    Ok(match who {
        Who::Student(id) => db
            .student_by_id(id)
            .await?
            .filter(|s| s.active)
            .map(Target::Student),
        Who::Group(id) => db.group_by_id(id).await?.map(Target::Group),
    })
}
