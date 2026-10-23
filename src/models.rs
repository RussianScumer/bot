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
    pub student_id: i64,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    /// Общий у всех уроков одной повторяющейся серии, `None` у разового.
    pub series_id: Option<i64>,
    pub status: LessonStatus,
    /// Напоминание об этом уроке уже отправлено.
    pub reminded: bool,
}

/// Урок, о котором, возможно, пора напомнить.
#[derive(Debug, Clone, FromRow)]
pub struct UpcomingLesson {
    pub lesson_id: i64,
    pub starts_at: DateTime<Utc>,
    /// Telegram id ученика: в личном чате это и id чата.
    pub user_id: i64,
    pub student_name: String,
    /// Самое близкое к уроку уже отправленное напоминание, в минутах до начала.
    pub sent_min: Option<i64>,
}

/// Урок вместе с учеником: для недели репетитора, карточки урока и `/my`.
#[derive(Debug, Clone, FromRow)]
pub struct LessonDetails {
    pub id: i64,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub series_id: Option<i64>,
    pub status: LessonStatus,
    pub student_id: i64,
    pub student_name: String,
    /// Telegram id ученика: в личном чате это и id чата.
    pub user_id: i64,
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
