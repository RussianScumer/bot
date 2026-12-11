//! Кабинеты фоновых задач: `scopes` возвращает по одному `Scope` на каждый
//! активный кабинет в порядке id. Модуль jobs обслуживает свой кабинет через его
//! `Db` и настройки, поэтому отправки и отметки одного кабинета не видят строк
//! другого, а приостановленный кабинет пропускается.
//!
//! Нечитаемые настройки кабинета логируются, и кабинет пропускается: ошибка
//! одного кабинета не мешает остальным. Ошибка только одна — чтение
//! `active_tutors`; её тик логирует целиком.

use crate::config::{Config, Configs};
use crate::db::Db;
use anyhow::Result;
use std::sync::Arc;

/// Кабинет, который тик может обслужить: его id, его настройки и его дескриптор базы.
pub(crate) struct Scope {
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
}

/// Кабинеты, которые можно обслуживать в этом тике: все активные, по одному на
/// кабинет. Ошибка только у чтения `active_tutors`; недоступные настройки
/// кабинета логируются, и этот кабинет пропускается.
pub(crate) async fn scopes(configs: &Configs, db: &Db) -> Result<Vec<Scope>> {
    let mut scopes = Vec::new();
    for tutor in db.active_tutors().await? {
        let scoped = db.scoped(tutor);
        let config = match configs.get(&scoped).await {
            Ok(config) => config,
            Err(err) => {
                log::error!("Не удалось прочитать настройки кабинета {tutor}: {err:#}");
                continue;
            }
        };
        scopes.push(Scope {
            tutor,
            config,
            db: scoped,
        });
    }
    Ok(scopes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-jobs-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        (db, path)
    }

    fn configs() -> Configs {
        Configs::new(Arc::new(testing::config()))
    }

    #[tokio::test]
    async fn scopes_returns_every_active_tutor() {
        let (db, path) = open("two").await;
        testing::two_tutors(&db, 1, 2).await;
        db.exec_test_sql(
            "INSERT INTO users (id, name) VALUES (3, 'Третий');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (3, 'Третий', 'suspended', '2026-12-10 10:00:00', '2026-12-10 10:00:00');",
        )
        .await
        .unwrap();

        let scopes = scopes(&configs(), &db).await.unwrap();
        assert_eq!(
            scopes.iter().map(|s| s.tutor).collect::<Vec<_>>(),
            vec![1, 2]
        );
        for scope in &scopes {
            assert_eq!(scope.tutor, scope.db.tenant().unwrap());
            assert_eq!(scope.config.id, scope.tutor);
        }

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scopes_skips_a_tutor_with_unreadable_settings() {
        let (db, path) = open("broken-settings").await;
        testing::two_tutors(&db, 1, 2).await;
        db.exec_test_sql("UPDATE app_settings SET reminder_minutes = '' WHERE owner_id = 2")
            .await
            .unwrap();

        let scopes = scopes(&configs(), &db).await.unwrap();
        assert_eq!(
            scopes.iter().map(|s| s.tutor).collect::<Vec<_>>(),
            vec![1]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scopes_returns_empty_without_active_tutors() {
        let (db, path) = open("empty").await;

        assert!(scopes(&configs(), &db).await.unwrap().is_empty());

        db.bootstrap_owner(1).await.unwrap();
        db.exec_test_sql("UPDATE tutors SET status = 'suspended' WHERE id = 1")
            .await
            .unwrap();
        assert!(scopes(&configs(), &db).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}