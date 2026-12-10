//! Общий гейт фоновых задач. Пока их чтения общие (слайсы 6–7), тик выполняется,
//! только если в базе ровно один кабинет и он активен: иначе напоминание одного
//! кабинета ушло бы по урокам другого, а глобальные отметки `digests_sent`/
//! `releases_sent` (ключи пока дневной и по версии) съели бы отправку второго кабинета.
//!
//! Состояние проверяется на каждом тике одной выборкой `Db::tutors`: второй кабинет
//! в любом статусе закрывает гейт, а приостановленный единственный — тоже, потому
//! что общие чтения jobs видят и его строки. Отказ ничего не отправляет и не ставит
//! отметок; в лог уходит одна строка на переход состояния.
//!
//! Снять гейт — в слайсе 11, после того как слайсы 6–7 добавят `tenant()` и
//! `owner_id = ?` в чтения jobs и появятся ключи `(owner_id, day)` / `(owner_id, id)`
//! для отметок. `scopes` — единственный переключатель: модули jobs не зовут
//! `Db::scoped` и не повторяют отказ сами.

use crate::config::{Config, Configs};
use crate::db::Db;
use crate::models::TutorStatus;
use anyhow::Result;
use std::sync::{Arc, Mutex};

/// Состояние гейта, о котором уже была строка в логе. Отказ по числу кабинетов
/// и отказ по приостановке — разные состояния: возврат к двум кабинетам после
/// приостановки должен снова попасть в лог.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GateState {
    Open,
    Closed,
    Suspended,
}

static GATE_STATE: Mutex<Option<GateState>> = Mutex::new(None);

/// true, если `next` отличается от последнего наблюдённого состояния; тогда
/// вызывающий пишет строку лога и запоминает состояние. Повтор того же
/// состояния молчит.
fn transition(last: &mut Option<GateState>, next: GateState) -> bool {
    if *last == Some(next) {
        return false;
    }
    *last = Some(next);
    true
}

fn observe(next: GateState) -> bool {
    let mut last = GATE_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    transition(&mut last, next)
}

/// Кабинет, который тик может обслужить: его id, его настройки и его дескриптор базы.
pub(crate) struct Scope {
    pub tutor: i64,
    pub config: Arc<Config>,
    pub db: Db,
}

/// Кабинеты, которые можно обслуживать в этом тике. Сейчас — ноль или один:
/// единственный кабинет базы, если он активен. Ошибка только у чтения `tutors`;
/// недоступные настройки кабинета логируются и дают пустой список.
///
/// Загрузка настроек идёт после проверки, поэтому отказ по числу кабинетов не
/// читает `app_settings`.
pub(crate) async fn scopes(configs: &Configs, db: &Db) -> Result<Vec<Scope>> {
    let tutors = db.tutors().await?;
    let [tutor] = tutors.as_slice() else {
        if observe(GateState::Closed) {
            log::error!(
                "Фоновые задачи остановлены: в базе {} кабинетов, а их чтения ещё не \
                 разделены по кабинетам; нужен ровно один кабинет (слайсы 6–7)",
                tutors.len()
            );
        }
        return Ok(Vec::new());
    };
    if tutor.status != TutorStatus::Active {
        if observe(GateState::Suspended) {
            log::warn!(
                "Кабинет {} приостановлен: фоновые задачи не выполняются",
                tutor.id
            );
        }
        return Ok(Vec::new());
    }
    let scoped = db.scoped(tutor.id);
    let config = match configs.get(&scoped).await {
        Ok(config) => config,
        Err(err) => {
                log::error!("Не удалось прочитать настройки кабинета {}: {err:#}", tutor.id);
            return Ok(Vec::new());
        }
    };
    // Гейт снова открыт: следующее закрытие (второй кабинет или приостановка)
    // должно попасть в лог заново.
    observe(GateState::Open);
    Ok(vec![Scope { tutor: tutor.id, config, db: scoped }])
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

    /// Второй кабинет одной командой: `tutors.id` ссылается на `users.id`, поэтому
    /// отдельная вставка `tutors` нарушила бы внешний ключ.
    async fn add_tutor(db: &Db, id: i64, status: &str) {
        db.exec_test_sql(&format!(
            "INSERT INTO users (id, name) VALUES ({id}, 'Кабинет {id}');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES ({id}, 'Кабинет {id}', '{status}', '2026-12-10 10:00:00', '2026-12-10 10:00:00');"
        ))
        .await
        .unwrap();
    }

    fn configs() -> Configs {
        Configs::new(Arc::new(testing::config()))
    }

    /// Два кабинета → единственный приостановленный → снова два: второй отказ по
    /// числу кабинетов следует за состоянием и не остаётся без строки в логе.
    #[test]
    fn refusal_is_logged_again_after_a_state_change() {
        let mut last = None;
        assert!(transition(&mut last, GateState::Closed));
        assert!(!transition(&mut last, GateState::Closed));
        assert!(transition(&mut last, GateState::Suspended));
        assert!(!transition(&mut last, GateState::Suspended));
        assert!(transition(&mut last, GateState::Closed));
        assert!(transition(&mut last, GateState::Open));
        assert!(!transition(&mut last, GateState::Open));
        assert!(transition(&mut last, GateState::Closed));
    }

    #[tokio::test]
    async fn scopes_returns_the_only_tutor() {
        let (db, path) = open("one").await;
        db.bootstrap_owner(1).await.unwrap();

        let scopes = scopes(&configs(), &db).await.unwrap();
        assert_eq!(scopes.len(), 1);
        assert_eq!(scopes[0].tutor, 1);
        assert_eq!(scopes[0].config.id, 1);
        assert_eq!(scopes[0].db.tenant().unwrap(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scopes_refuses_a_second_tutor() {
        let (db, path) = open("two").await;
        db.bootstrap_owner(1).await.unwrap();
        add_tutor(&db, 2, "active").await;

        assert!(scopes(&configs(), &db).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scopes_refuses_a_suspended_second_tutor() {
        // `active_tutors` его не видит, а общие чтения jobs — видят: гейт считает все строки.
        let (db, path) = open("two-suspended").await;
        db.bootstrap_owner(1).await.unwrap();
        add_tutor(&db, 2, "suspended").await;

        assert_eq!(db.active_tutors().await.unwrap(), vec![1]);
        assert!(scopes(&configs(), &db).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scopes_refuses_a_suspended_only_tutor() {
        let (db, path) = open("suspended").await;
        db.bootstrap_owner(1).await.unwrap();
        db.exec_test_sql("UPDATE tutors SET status = 'suspended' WHERE id = 1")
            .await
            .unwrap();

        assert!(scopes(&configs(), &db).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scopes_refuses_an_empty_database() {
        let (db, path) = open("empty").await;

        assert!(scopes(&configs(), &db).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}