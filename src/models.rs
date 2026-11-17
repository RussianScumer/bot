use chrono::{DateTime, Utc};
use sqlx::FromRow;

#[derive(Debug, Clone, FromRow)]
pub struct User {
    pub id: i64,
    pub username: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct Student {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub note: Option<String>,
    pub active: bool,
}

/// Отменённый урок остаётся в базе, но не занимает время.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum LessonStatus {
    Active,
    Cancelled,
}

#[derive(Debug, Clone, FromRow)]
pub struct Lesson {
    pub id: i64,
    /// Ученик разового или серийного урока; `None` у группового.
    pub student_id: Option<i64>,
    /// Группа группового урока; `None` у урока ученика.
    pub group_id: Option<i64>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    /// Общий у всех уроков одной повторяющейся серии, `None` у разового.
    pub series_id: Option<i64>,
    pub status: LessonStatus,
    /// Напоминание об этом уроке уже отправлено.
    pub reminded: bool,
}

/// Группа учеников с общими уроками.
#[derive(Debug, Clone, FromRow)]
pub struct Group {
    pub id: i64,
    pub name: String,
}

/// Чей урок: ученика или группы. Хранится в `lessons.student_id` или `lessons.group_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Student(i64),
    Group(i64),
}

/// Урок, о котором, возможно, пора напомнить.
#[derive(Debug, Clone, FromRow)]
pub struct UpcomingLesson {
    pub lesson_id: i64,
    pub starts_at: DateTime<Utc>,
    /// Имя ученика или `👥 <группа>` у группового урока.
    pub title: String,
    /// Самое близкое к уроку уже отправленное напоминание, в минутах до начала.
    pub sent_min: Option<i64>,
    /// Ссылка на трансляцию ученика или группы урока.
    pub stream_url: Option<String>,
}

/// Урок с подписью: для недели репетитора, карточки урока и `/my`.
#[derive(Debug, Clone, FromRow)]
pub struct LessonDetails {
    pub id: i64,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub series_id: Option<i64>,
    pub status: LessonStatus,
    /// Ученик урока; `None` у группового.
    pub student_id: Option<i64>,
    /// Группа урока; `None` у урока ученика.
    pub group_id: Option<i64>,
    /// Имя ученика или `👥 <группа>` у группового урока.
    pub title: String,
    /// Ссылка на трансляцию ученика или группы урока.
    pub stream_url: Option<String>,
}

/// Приглашение по ссылке `t.me/<бот>?start=<token>`.
#[derive(Debug, Clone, FromRow)]
pub struct Invite {
    pub id: i64,
    pub token: String,
    /// Имя и заметка для карточки будущего ученика.
    pub name: String,
    pub note: Option<String>,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Telegram id того, кто принял приглашение; `None`, пока не принято.
    pub used_by: Option<i64>,
}

/// Что за материал: текст или файл одного из типов Telegram.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum MaterialKind {
    Text,
    Document,
    Photo,
    Video,
    Audio,
    Voice,
}

/// Материал к уроку: комментарий репетитора или файл с подписью.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Material {
    pub id: i64,
    pub kind: MaterialKind,
    /// Файл в Telegram, `None` у текста. Бот пересылает файл по нему, не скачивая.
    pub file_id: Option<String>,
    /// Текст сообщения или подпись к файлу.
    pub text: Option<String>,
}

/// Работа ученика к уроку: материал плюс имя ученика (JOIN students).
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Work {
    pub id: i64,
    pub kind: MaterialKind,
    pub file_id: Option<String>,
    pub text: Option<String>,
    pub student_name: String,
}

impl From<&Work> for Material {
    fn from(work: &Work) -> Material {
        Material {
            id: work.id,
            kind: work.kind,
            file_id: work.file_id.clone(),
            text: work.text.clone(),
        }
    }
}

/// Чем станет следующее сообщение: материал, ссылка, задание ДЗ или работа ученика.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum DraftKind {
    Materials,
    Link,
    Homework,
    Submission,
}
