//! Кто обслуживает одно обновление: кабинет, его конфиг и роль отправителя.
//!
//! Резолверы бота — единственные, кто зовёт `Db::scoped`: выше по стеку
//! `AppContext` хранит общую базу без кабинета, ниже передаются только значения
//! `Current`.

use super::role::Role;
use crate::config::{Config, Configs};
use crate::db::Db;
use anyhow::Result;
use std::sync::Arc;
use teloxide::types::User as TelegramUser;

/// То, что диспетчер отдаёт каждому обработчику: общая база, кэш конфигов процесса
/// и конфиг на случай обновления без кабинета.
#[derive(Clone)]
pub struct AppContext {
    pub base: Arc<Config>,
    pub configs: Arc<Configs>,
    pub db: Db,
    /// Самостоятельная регистрация кабинетов в чате: значение `PUBLIC_REGISTRATION`,
    /// прочитанное один раз на старте. По умолчанию закрыто, старт передаёт флаг
    /// builder’ом, тесты — литералом.
    pub registration_open: bool,
}

/// Отправитель вместе с кабинетом, который его обслуживает. Живёт одно обновление.
pub struct Current {
    pub config: Arc<Config>,
    pub db: Db,
    pub role: Role,
}

impl AppContext {
    pub fn new(base: Arc<Config>, configs: Arc<Configs>, db: Db) -> AppContext {
        AppContext {
            base,
            configs,
            db,
            registration_open: false,
        }
    }

    /// Включает мастер регистрации: старт передаёт `config::public_registration()`,
    /// тесты — литерал.
    pub fn with_registration(mut self, open: bool) -> AppContext {
        self.registration_open = open;
        self
    }

    /// Кабинет отправителя по правилу 5: свой активный кабинет, затем сохранённый
    /// `active_tutor_id`, затем членства. Без кабинета — сегодняшний путь
    /// постороннего: общий конфиг, база без кабинета и `Role::Stranger`.
    ///
    /// Резолвер только читает: `active_tutor` не пишет выбор, а `Configs::get` не
    /// засевает настройки. Строку пользователя сохраняет `commands::answer` до
    /// вызова, как и раньше.
    pub async fn resolve(&self, from: Option<&TelegramUser>) -> Result<Current> {
        let Some(from) = from else {
            return Ok(self.stranger());
        };
        let user_id = from.id.0 as i64;
        let Some(tutor) = self.db.active_tutor(user_id).await? else {
            return Ok(self.stranger());
        };
        let current = self.for_tutor(tutor, user_id).await?;
        // Кабинет без роли прав не даёт: та же ветка, что и без кабинета.
        if matches!(current.role, Role::Stranger) {
            return Ok(self.stranger());
        }
        Ok(current)
    }

    /// `Current` для кабинета, который выбрала не роль отправителя, а строка
    /// приглашения. Роль в этом кабинете считает `Role::of`; `Stranger` не
    /// схлопывается — вызывающий решает, что делать с посторонним.
    pub async fn for_tutor(&self, tutor: i64, user_id: i64) -> Result<Current> {
        let db = self.db.scoped(tutor);
        let config = self.configs.get(&db).await?;
        let role = Role::of(&config, &db, user_id).await?;
        Ok(Current { config, db, role })
    }

    /// Сегодняшний путь постороннего: ровно те значения, которые обработчики
    /// получали до слайса. Права решает `role`, а не `config.is_admin`.
    fn stranger(&self) -> Current {
        Current { config: self.base.clone(), db: self.db.clone(), role: Role::Stranger }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::User;
    use crate::web::testing;

    const TUTOR: i64 = 900;
    /// Текст отказа базы без кабинета: его получает посторонний.
    const NO_SCOPE: &str = "запрос без репетитора: нет контекста";

    /// Общий конфиг процесса: id кабинета (ADMIN_ID в проде) и разбираемые списки
    /// напоминаний — из `test_default()` строка настроек обратно не разбирается.
    fn config() -> Config {
        let mut config = testing::config().with_behavior(|behavior| {
            behavior.reminders = vec![1440];
            behavior.payment_reminders = vec![3];
            behavior.homework_reminders = vec![24];
        });
        config.id = TUTOR;
        config
    }

    /// База на временном файле, как в остальных модулях бота.
    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "bot-test-context-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    /// Отправитель обновления: id и обязательные поля Telegram-пользователя.
    fn telegram_user(id: i64) -> TelegramUser {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "is_bot": false,
            "first_name": "Тест",
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn tutor_gets_own_config_and_scope() {
        let (db, path) = open("ctx-tutor").await;
        db.bootstrap_owner(TUTOR).await.unwrap();
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        let current = ctx.resolve(Some(&telegram_user(TUTOR))).await.unwrap();
        assert!(matches!(current.role, Role::Tutor));
        assert_eq!(current.config.id, TUTOR);
        assert_eq!(current.db.tenant().unwrap(), TUTOR);
        // Конфиг кабинета из кэша, а не общий конфиг процесса.
        assert!(!Arc::ptr_eq(&current.config, &base));

        // Повторный резолвер того же отправителя берёт тот же Arc из кэша.
        let again = ctx.resolve(Some(&telegram_user(TUTOR))).await.unwrap();
        assert!(Arc::ptr_eq(&current.config, &again.config));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_uses_sole_tutor() {
        let (db, path) = open("ctx-student").await;
        db.bootstrap_owner(TUTOR).await.unwrap();
        db.upsert_user(&User { id: 42, username: None, name: "Маша".to_string() })
            .await
            .unwrap();
        // Ученик единственного кабинета: люди читаются строго по владельцу, а
        // строка без владельца до стартовой заливки боту не отдаётся.
        db.add_student(42, "Маша", None).await.unwrap();
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        let current = ctx.resolve(Some(&telegram_user(42))).await.unwrap();
        assert!(matches!(&current.role, Role::Student(student) if student.name == "Маша"));
        assert_eq!(current.config.id, TUTOR);
        assert_eq!(current.db.tenant().unwrap(), TUTOR);
        // Резолвер только читает: выбор кабинета и строка настроек не записаны.
        assert_eq!(db.user_role(42).await.unwrap().unwrap().active_tutor_id, None);
        assert!(db.app_settings().await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn deactivated_student_is_stranger_without_scope() {
        let (db, path) = open("ctx-deactivated").await;
        db.bootstrap_owner(TUTOR).await.unwrap();
        db.upsert_user(&User { id: 42, username: None, name: "Маша".to_string() })
            .await
            .unwrap();
        db.add_student(42, "Маша", None).await.unwrap();
        db.deactivate_student(42).await.unwrap();
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        let current = ctx.resolve(Some(&telegram_user(42))).await.unwrap();
        assert!(matches!(current.role, Role::Stranger));
        assert!(Arc::ptr_eq(&current.config, &base));
        assert_eq!(current.db.tenant().unwrap_err().to_string(), NO_SCOPE);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn for_tutor_scopes_given_tutor() {
        let (db, path) = open("ctx-for-tutor").await;
        db.bootstrap_owner(TUTOR).await.unwrap();
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        // Кабинет из приглашения — настоящий кабинет и для постороннего.
        let current = ctx.for_tutor(TUTOR, 42).await.unwrap();
        assert!(matches!(current.role, Role::Stranger));
        assert_eq!(current.config.id, TUTOR);
        assert_eq!(current.db.tenant().unwrap(), TUTOR);
        // Конфиг кабинета из кэша, а не общий конфиг процесса.
        assert!(!Arc::ptr_eq(&current.config, &base));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stranger_gets_base_and_no_scope() {
        let (db, path) = open("ctx-stranger").await;
        db.bootstrap_owner(TUTOR).await.unwrap();
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        let current = ctx.resolve(Some(&telegram_user(777))).await.unwrap();
        assert!(matches!(current.role, Role::Stranger));
        assert!(Arc::ptr_eq(&current.config, &base));
        assert_eq!(current.db.tenant().unwrap_err().to_string(), NO_SCOPE);
        // Резолвер только читает: строки пользователя после него нет.
        assert!(db.user_by_id(777).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn resolve_without_sender_is_stranger() {
        let (db, path) = open("ctx-no-sender").await;
        db.bootstrap_owner(TUTOR).await.unwrap();
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        // Сообщение канала без отправителя не получает кабинет случайно.
        let current = ctx.resolve(None).await.unwrap();
        assert!(matches!(current.role, Role::Stranger));
        assert!(Arc::ptr_eq(&current.config, &base));
        assert_eq!(current.db.tenant().unwrap_err().to_string(), NO_SCOPE);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn signup_is_closed_by_default() {
        let (db, path) = open("ctx-signup-flag").await;
        let base = Arc::new(config());
        let ctx = AppContext::new(base.clone(), Arc::new(Configs::new(base.clone())), db.clone());

        // В проде флаг закрыт по умолчанию; включить его может старт или тест.
        assert!(!ctx.registration_open);
        assert!(ctx.with_registration(true).registration_open);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}