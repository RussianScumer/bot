use crate::models::{Student, User};
use anyhow::{Context, Result};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::str::FromStr;

#[derive(Clone)]
pub struct Db {
    pool: SqlitePool,
}

impl Db {
    /// Открывает базу (создаёт файл, если его нет) и применяет миграции.
    pub async fn connect(url: &str) -> Result<Db> {
        let options = SqliteConnectOptions::from_str(url)
            .with_context(|| format!("некорректный адрес базы «{url}»"))?
            .create_if_missing(true);

        let pool = SqlitePoolOptions::new()
            .connect_with(options)
            .await
            .with_context(|| format!("не удалось подключиться к базе «{url}»"))?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("не удалось применить миграции")?;

        Ok(Db { pool })
    }

    /// Добавляет пользователя или обновляет username и имя, если он уже есть.
    pub async fn upsert_user(&self, user: &User) -> Result<()> {
        sqlx::query(
            "INSERT INTO users (id, username, name) VALUES (?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET username = excluded.username, name = excluded.name",
        )
        .bind(user.id)
        .bind(&user.username)
        .bind(&user.name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn users(&self) -> Result<Vec<User>> {
        let users = sqlx::query_as::<_, User>("SELECT id, username, name FROM users ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        Ok(users)
    }

    pub async fn user_by_id(&self, id: i64) -> Result<Option<User>> {
        let user = sqlx::query_as::<_, User>("SELECT id, username, name FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(user)
    }

    /// Ищет пользователя по username без учёта регистра; ведущий «@» допускается.
    pub async fn user_by_username(&self, username: &str) -> Result<Option<User>> {
        let username = username.strip_prefix('@').unwrap_or(username);
        let user = sqlx::query_as::<_, User>(
            "SELECT id, username, name FROM users WHERE username = ? COLLATE NOCASE",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        Ok(user)
    }

    /// Делает пользователя учеником (upsert). Если он уже есть в списке,
    /// запись снова становится активной с тем же id и новым именем;
    /// заметка меняется, только если передана новая.
    pub async fn add_student(
        &self,
        user_id: i64,
        name: &str,
        note: Option<&str>,
    ) -> Result<Student> {
        let student = sqlx::query_as::<_, Student>(
            "INSERT INTO students (user_id, name, note) VALUES (?, ?, ?)
             ON CONFLICT(user_id) DO UPDATE
                 SET name = excluded.name,
                     note = COALESCE(excluded.note, students.note),
                     active = 1
             RETURNING id, user_id, name, note, active",
        )
        .bind(user_id)
        .bind(name)
        .bind(note)
        .fetch_one(&self.pool)
        .await?;
        Ok(student)
    }

    pub async fn active_students(&self) -> Result<Vec<Student>> {
        let students = sqlx::query_as::<_, Student>(
            "SELECT id, user_id, name, note, active FROM students WHERE active = 1 ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(students)
    }

    /// Мягкое удаление: строка остаётся, чтобы на неё могли ссылаться уроки.
    /// Ищет по Telegram id пользователя, как и `add_student`.
    /// Возвращает `false`, если такого активного ученика нет.
    pub async fn deactivate_student(&self, user_id: i64) -> Result<bool> {
        let result = sqlx::query("UPDATE students SET active = 0 WHERE user_id = ? AND active = 1")
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// `None` стирает заметку. Возвращает `false`, если ученика с таким id нет.
    pub async fn update_student_note(&self, id: i64, note: Option<&str>) -> Result<bool> {
        let result = sqlx::query("UPDATE students SET note = ? WHERE id = ?")
            .bind(note)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: i64, username: Option<&str>, name: &str) -> User {
        User {
            id,
            username: username.map(str::to_string),
            name: name.to_string(),
        }
    }

    #[tokio::test]
    async fn users_survive_restart_and_get_updated() {
        let path = std::env::temp_dir().join(format!("bot-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());

        // Первый запуск: файл создаётся, два разных аккаунта пишут боту.
        let db = Db::connect(&url).await.unwrap();
        assert!(path.exists());
        db.upsert_user(&user(1, Some("ivan"), "Иван"))
            .await
            .unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();
        drop(db);

        // Перезапуск: список на месте, миграция повторно не ломается.
        let db = Db::connect(&url).await.unwrap();
        let names: Vec<_> = db
            .users()
            .await
            .unwrap()
            .into_iter()
            .map(|u| u.name)
            .collect();
        assert_eq!(names, ["Иван", "Мария"]);

        // Смена имени и username: запись обновляется, а не дублируется.
        db.upsert_user(&user(1, None, "Иван Петров")).await.unwrap();
        let users = db.users().await.unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].name, "Иван Петров");
        assert_eq!(users[0].username, None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn students_soft_delete_and_reactivate() {
        let path =
            std::env::temp_dir().join(format!("bot-test-students-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        db.upsert_user(&user(1, Some("Ivan"), "Иван"))
            .await
            .unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();

        // Поиск по username: регистр и «@» не важны, неизвестный — None.
        assert_eq!(db.user_by_username("@ivan").await.unwrap().unwrap().id, 1);
        assert!(db.user_by_username("nobody").await.unwrap().is_none());

        let ivan = db
            .add_student(1, "Иван", Some("9 класс, алгебра"))
            .await
            .unwrap();
        assert!(ivan.active);
        db.add_student(2, "Мария", None).await.unwrap();

        // Повторное добавление активного: та же запись, новое имя, заметка цела.
        let again = db.add_student(1, "Ваня", None).await.unwrap();
        assert_eq!(again.id, ivan.id);
        assert_eq!(again.name, "Ваня");
        assert_eq!(again.note.as_deref(), Some("9 класс, алгебра"));

        assert!(
            db.update_student_note(ivan.id, Some("10 класс"))
                .await
                .unwrap()
        );
        assert!(!db.update_student_note(999, None).await.unwrap());

        // Деактивация: пропадает из списка, повторная — false.
        assert!(db.deactivate_student(ivan.user_id).await.unwrap());
        assert!(!db.deactivate_student(ivan.user_id).await.unwrap());
        let names: Vec<_> = db
            .active_students()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["Мария"]);

        // Возврат деактивированного: тот же id, активен, новое имя.
        let back = db.add_student(1, "Иван П.", None).await.unwrap();
        assert_eq!(back.id, ivan.id);
        assert!(back.active);
        assert_eq!(back.name, "Иван П.");
        assert_eq!(back.note.as_deref(), Some("10 класс"));
        assert_eq!(db.active_students().await.unwrap().len(), 2);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lessons_table_maps_to_model() {
        use crate::models::{Lesson, LessonStatus};
        use chrono::{TimeZone, Utc};

        let path = std::env::temp_dir().join(format!("bot-test-lessons-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();

        // Методов для уроков ещё нет, поэтому вставляем напрямую.
        let starts_at = Utc.with_ymd_and_hms(2026, 10, 22, 13, 0, 0).unwrap();
        let ends_at = Utc.with_ymd_and_hms(2026, 10, 22, 14, 0, 0).unwrap();
        sqlx::query("INSERT INTO lessons (student_id, starts_at, ends_at) VALUES (?, ?, ?)")
            .bind(ivan.id)
            .bind(starts_at)
            .bind(ends_at)
            .execute(&db.pool)
            .await
            .unwrap();

        // Значения по умолчанию: разовый, активный, без напоминания.
        let lesson = sqlx::query_as::<_, Lesson>(
            "SELECT id, student_id, starts_at, ends_at, series_id, status, reminded FROM lessons",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(lesson.student_id, ivan.id);
        assert_eq!(lesson.starts_at, starts_at);
        assert_eq!(lesson.ends_at, ends_at);
        assert_eq!(lesson.series_id, None);
        assert_eq!(lesson.status, LessonStatus::Active);
        assert!(!lesson.reminded);

        // Ограничения схемы: неизвестный статус и конец раньше начала.
        let bad_status = sqlx::query(
            "INSERT INTO lessons (student_id, starts_at, ends_at, status) VALUES (?, ?, ?, 'done')",
        )
        .bind(ivan.id)
        .bind(starts_at)
        .bind(ends_at)
        .execute(&db.pool)
        .await;
        assert!(bad_status.is_err());
        let reversed =
            sqlx::query("INSERT INTO lessons (student_id, starts_at, ends_at) VALUES (?, ?, ?)")
                .bind(ivan.id)
                .bind(ends_at)
                .bind(starts_at)
                .execute(&db.pool)
                .await;
        assert!(reversed.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
