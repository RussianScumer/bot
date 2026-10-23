//! Кто нажал кнопку или написал команду. Роль определяется один раз в начале обработки,
//! а права дальше решает `match` по паре «роль и действие»: так проверку не забыть
//! ни в одной ветке.

use crate::config::Config;
use crate::db::Db;
use crate::models::Student;
use anyhow::Result;

pub enum Role {
    /// Может всё.
    Tutor,
    /// Активный ученик: только «не смогу прийти» и только по своим урокам.
    Student(Student),
    /// Убранный из списка ученик или посторонний: ничего.
    Stranger,
}

impl Role {
    /// Репетитор узнаётся без базы, поэтому для него ошибки быть не может.
    pub async fn of(config: &Config, db: &Db, user_id: i64) -> Result<Role> {
        if config.is_admin(user_id) {
            return Ok(Role::Tutor);
        }
        Ok(match db.student_by_user_id(user_id).await? {
            Some(student) if student.active => Role::Student(student),
            _ => Role::Stranger,
        })
    }
}
