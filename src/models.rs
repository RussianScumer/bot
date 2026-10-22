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
