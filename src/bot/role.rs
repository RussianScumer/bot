//! Кто нажал кнопку или написал команду. Роль определяется один раз в начале обработки,
//! а права дальше решает `match` по паре «роль и действие»: так проверку не забыть
//! ни в одной ветке.

use crate::config::Config;
use crate::db::Db;
use crate::models::{Parent, Student};
use anyhow::Result;

pub enum Role {
    /// Может всё.
    Tutor,
    /// Активный ученик: только «не смогу прийти» и только по своим урокам.
    Student(Student),
    /// Активный родитель: только чтение данных своих детей.
    Parent(Parent),
    /// Убранный из списка ученик или родитель, посторонний: ничего.
    Stranger,
}

impl Role {
    /// Репетитор узнаётся без базы, поэтому для него ошибки быть не может.
    pub async fn of(config: &Config, db: &Db, user_id: i64) -> Result<Role> {
        if config.is_admin(user_id) {
            return Ok(Role::Tutor);
        }
        let student = db.student_by_user_id(user_id).await?;
        // Один человек — одна роль: ученик приоритетнее родителя.
        let parent = if student.as_ref().is_some_and(|student| student.active) {
            None
        } else {
            db.parent_by_user_id(user_id).await?
        };
        Ok(Role::from_records(config, user_id, student, parent))
    }

    /// Роль из уже загруженных записей. Веб-аутентификация читает id, ученика и
    /// родителя одним снимком базы, поэтому привязка Telegram не может подменить
    /// пользователя между запросами; решение о роли принимается по тем же правилам,
    /// что в `of`: репетитор, затем активный ученик, затем активный родитель.
    pub fn from_records(
        config: &Config,
        user_id: i64,
        student: Option<Student>,
        parent: Option<Parent>,
    ) -> Role {
        if config.is_admin(user_id) {
            return Role::Tutor;
        }
        if let Some(student) = student.filter(|student| student.active) {
            return Role::Student(student);
        }
        match parent {
            Some(parent) if parent.active => Role::Parent(parent),
            _ => Role::Stranger,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing;

    #[tokio::test]
    async fn resolution_order() {
        let app = testing::app("role-order").await;
        let (config, db) = (&app.state.config, &app.state.db);
        // Репетитор узнаётся без базы, посторонний — без записей.
        assert!(matches!(Role::of(config, db, config.id).await.unwrap(), Role::Tutor));
        assert!(matches!(Role::of(config, db, 777).await.unwrap(), Role::Stranger));
        // Активный ученик и активный родитель.
        testing::student(db, 42, "Иван").await;
        testing::parent(db, 55, "Ольга").await;
        assert!(matches!(Role::of(config, db, 42).await.unwrap(), Role::Student(_)));
        assert!(matches!(Role::of(config, db, 55).await.unwrap(), Role::Parent(_)));
        // Один человек — одна роль: ученик приоритетнее родителя.
        testing::parent(db, 42, "Ольга").await;
        assert!(matches!(Role::of(config, db, 42).await.unwrap(), Role::Student(_)));
        // Неактивный ученик уступает активному родителю.
        db.deactivate_student(42).await.unwrap();
        assert!(matches!(Role::of(config, db, 42).await.unwrap(), Role::Parent(_)));
    }

    #[tokio::test]
    async fn inactive_parent_is_stranger() {
        let app = testing::app("role-gone").await;
        let (config, db) = (&app.state.config, &app.state.db);
        testing::parent(db, 55, "Ольга").await;
        assert!(matches!(Role::of(config, db, 55).await.unwrap(), Role::Parent(_)));
        db.deactivate_parent(55).await.unwrap();
        assert!(matches!(Role::of(config, db, 55).await.unwrap(), Role::Stranger));
    }
}
