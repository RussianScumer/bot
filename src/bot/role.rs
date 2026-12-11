//! Кто нажал кнопку или написал команду. Роль определяется один раз в начале обработки,
//! а права дальше решает `match` по паре «роль и действие»: так проверку не забыть
//! ни в одной ветке.

use crate::config::Config;
use crate::db::Db;
use crate::models::{Parent, Student};
use anyhow::Result;

#[derive(Clone)]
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
        let student = testing::student(db, 42, "Иван").await;
        testing::parent(db, 55, "Ольга").await;
        assert!(matches!(Role::of(config, db, 42).await.unwrap(), Role::Student(_)));
        assert!(matches!(Role::of(config, db, 55).await.unwrap(), Role::Parent(_)));
        // Старое пересечение решается как раньше: ученик приоритетнее родителя.
        let parent = Parent { id: 1, user_id: 42, name: "Ольга".into(), active: true };
        assert!(matches!(
            Role::from_records(config, 42, Some(student.clone()), Some(parent)),
            Role::Student(_)
        ));
        // Новую пару «ученик + родитель» создать уже нельзя.
        let now = chrono::Utc::now();
        let token = crate::invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            crate::models::InviteKind::Parent,
            now,
            now + chrono::TimeDelta::days(7),
        )
        .await
        .unwrap();
        let err = db.accept_parent_invite(&token, 42, now).await.unwrap().unwrap_err();
        assert_eq!(err, crate::invite::InviteError::AlreadyStudent);
        // Убранный ученик остаётся без роли; родителем он уже не станет.
        db.deactivate_student(42).await.unwrap();
        assert!(matches!(Role::of(config, db, 42).await.unwrap(), Role::Stranger));
        assert!(matches!(Role::of(config, db, 55).await.unwrap(), Role::Parent(_)));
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

    #[tokio::test]
    async fn a_second_tutor_is_a_tutor_only_in_its_workspace() {
        let app = testing::app("role-two-tutors").await;
        let other = testing::second_tutor(&app).await;
        let db1 = app.state.db.scoped(testing::TUTOR_ID);
        let db2 = app.state.db.scoped(other);
        let c1 = app.state.configs.get(&db1).await.unwrap();
        let c2 = app.state.configs.get(&db2).await.unwrap();

        assert!(matches!(
            Role::of(&c1, &db1, testing::TUTOR_ID).await.unwrap(),
            Role::Tutor
        ));
        assert!(matches!(Role::of(&c2, &db2, other).await.unwrap(), Role::Tutor));
        // Личность репетитора — роль только его кабинета.
        assert!(matches!(
            Role::of(&c1, &db1, other).await.unwrap(),
            Role::Stranger
        ));
        assert!(matches!(
            Role::of(&c2, &db2, testing::TUTOR_ID).await.unwrap(),
            Role::Stranger
        ));

        testing::student(&db2, 66, "Маша").await;
        assert!(matches!(Role::of(&c2, &db2, 66).await.unwrap(), Role::Student(_)));
        assert!(matches!(Role::of(&c1, &db1, 66).await.unwrap(), Role::Stranger));
        assert_eq!(db1.active_tutor(66).await.unwrap(), Some(other));
    }
}
