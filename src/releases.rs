//! Новости версии: при запуске бот один раз рассылает репетитору и активным ученикам
//! верхнюю (самую новую) запись из `src/RELEASES.md`. Старые записи не рассылаются никогда.
//!
//! Файл лежит в `src/`, а не в корне: `.dockerignore` исключает корневые `*.md`, а
//! `Dockerfile` копирует в сборку только `src` и `migrations`, иначе `include_str!`
//! не нашёл бы файл при сборке образа.

use crate::config::{Config, Configs};
use crate::db::Db;
use crate::jobs;
use crate::notify;
use std::{collections::HashSet, sync::Arc, time::Duration};
use teloxide::prelude::*;

const RELEASES: &str = include_str!("RELEASES.md");

const WARNING: &str = "⚠️ Бот ещё в разработке: что-то может работать не так или поменяться. Отмены, переносы и другие вопросы по занятиям обязательно согласовывайте с репетитором лично — бот этого не заменяет.";

/// Пауза между сообщениями: не больше 10 в секунду при лимите Telegram около 30 в секунду
/// для бота. Сообщение уходит в каждый чат один раз, поэтому лимит на чат не мешает.
const PAUSE: Duration = Duration::from_millis(100);

#[derive(Debug, PartialEq, Eq)]
struct Release {
    id: String,
    body: String,
}

/// Разбирает файл: строка `## ` начинает запись, всё до неё игнорируется.
/// Порядок как в файле, первая запись — самая новая.
fn parse(src: &str) -> Vec<Release> {
    let mut entries: Vec<(String, Vec<&str>)> = Vec::new();
    for line in src.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            entries.push((rest.trim().to_string(), Vec::new()));
        } else if let Some((_, lines)) = entries.last_mut() {
            lines.push(line);
        }
    }
    entries
        .into_iter()
        .map(|(id, lines)| Release {
            id,
            body: lines.join("\n").trim().to_string(),
        })
        .collect()
}

fn message(body: &str) -> String {
    format!("Что нового в боте:\n\n{body}\n\n{WARNING}")
}

/// Репетитор первым, затем ученики; повторы убираются, остаётся первое вхождение.
fn recipients(tutor: i64, students: &[i64]) -> Vec<i64> {
    let mut seen = HashSet::new();
    std::iter::once(tutor)
        .chain(students.iter().copied())
        .filter(|id| seen.insert(*id))
        .collect()
}

/// Фоновая задача: один раз за запуск. Ошибки базы только пишутся в лог.
pub async fn announce(bot: Bot, configs: Arc<Configs>, db: Db) {
    if let Err(err) = announce_once(&bot, &configs, &db).await {
        log::error!("Не удалось разослать новости версии: {err:#}");
    }
}

/// Один проход по кабинетам. Ошибка кабинета логируется и не мешает другим;
/// ошибка списка кабинетов — общая; отказ гейта не ставит отметку `releases_sent`,
/// поэтому после него рассылка следующего запуска идёт заново.
pub(crate) async fn announce_once(bot: &Bot, configs: &Configs, db: &Db) -> anyhow::Result<()> {
    for scope in jobs::scopes(configs, db).await? {
        if let Err(err) = send_newest(bot, &scope.config, &scope.db).await {
            log::error!(
                "Не удалось разослать новости версии кабинету {}: {err:#}",
                scope.tutor
            );
        }
    }
    Ok(())
}

async fn send_newest(bot: &Bot, config: &Config, db: &Db) -> anyhow::Result<()> {
    let Some(newest) = parse(RELEASES).into_iter().next() else {
        return Ok(());
    };
    let students: Vec<i64> = db
        .active_students()
        .await?
        .into_iter()
        .map(|s| s.user_id)
        .collect();
    let to = recipients(config.id, &students);
    // Сначала отметка, потом отправка: если бот упадёт посреди рассылки, остальные
    // не получат новости, зато после перезапуска никто не получит их дважды.
    if !db.mark_release(&newest.id).await? {
        return Ok(());
    }
    let text = message(&newest.body);
    log::info!(
        "Рассылаю новости версии {}: {} получателей",
        newest.id,
        to.len()
    );
    let mut delivered = 0;
    for (i, user_id) in to.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(PAUSE).await;
        }
        if notify::send(bot, *user_id, text.clone()).await {
            delivered += 1;
        }
    }
    log::info!(
        "Новости версии {}: доставлено {delivered} из {}",
        newest.id,
        to.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web::testing;
    use chrono::NaiveDate;
    use std::sync::Mutex;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path = std::env::temp_dir()
            .join(format!("bot-test-releases-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        (db, path)
    }

    #[test]
    fn parses_entries_newest_first() {
        let src = "# Заголовок\n\nпреамбула\n\n## 2026-10-29\n\nСтрока 1\n\nСтрока 2\n\n## 2026-10-28 \nОдна строка\n";
        assert_eq!(
            parse(src),
            vec![
                Release {
                    id: "2026-10-29".into(),
                    body: "Строка 1\n\nСтрока 2".into()
                },
                Release {
                    id: "2026-10-28".into(),
                    body: "Одна строка".into()
                },
            ]
        );
        assert!(parse("").is_empty());
        assert!(parse("только текст").is_empty());
    }

    #[test]
    fn message_ends_with_warning() {
        assert_eq!(
            message("Тест"),
            "Что нового в боте:\n\nТест\n\n⚠️ Бот ещё в разработке: что-то может работать не так или поменяться. Отмены, переносы и другие вопросы по занятиям обязательно согласовывайте с репетитором лично — бот этого не заменяет."
        );
    }

    #[test]
    fn tutor_first_without_duplicates() {
        assert_eq!(recipients(1, &[3, 1, 2, 3]), vec![1, 3, 2]);
        assert_eq!(recipients(1, &[]), vec![1]);
    }

    #[test]
    fn embedded_file_is_valid() {
        let releases = parse(RELEASES);
        assert!(!releases.is_empty());
        let mut seen = HashSet::new();
        for r in &releases {
            let date = r.id.get(..10).expect("id короче даты");
            NaiveDate::parse_from_str(date, "%Y-%m-%d").expect("id начинается не с даты");
            let suffix = &r.id[10..];
            if !suffix.is_empty() {
                let n: u32 = suffix
                    .strip_prefix('.')
                    .and_then(|n| n.parse().ok())
                    .expect("суффикс id должен быть .N");
                assert!(n >= 2, "суффикс id начинается с .2: {}", r.id);
            }
            assert!(seen.insert(r.id.clone()), "повторный id {}", r.id);
            assert!(!r.body.is_empty(), "пустая запись {}", r.id);
            assert!(
                message(&r.body).chars().count() <= 4096,
                "слишком длинная запись {}",
                r.id
            );
        }
    }

    #[tokio::test]
    async fn announce_once_refuses_two_tutors_without_marking() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let bot = Bot::new(testing::TOKEN).set_api_url(testing::send_stub(log.clone()).await);
        let configs = Configs::new(Arc::new(testing::config()));
        let (db, path) = open("two-tutors").await;
        db.bootstrap_owner(1).await.unwrap();
        db.exec_test_sql(
            "INSERT INTO users (id, name) VALUES (2, 'Второй');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Второй', 'active', '2026-12-10 10:00:00', '2026-12-10 10:00:00');",
        )
        .await
        .unwrap();

        // Два кабинета: гейт закрыт, отметка версии не тратится, сообщений нет.
        announce_once(&bot, &configs, &db).await.unwrap();
        assert!(testing::sent(&log).is_empty());

        // Второй кабинет удалён: следующий запуск рассылает новости —
        // значит, отказ отметку не съел. Получатель — репетитор рассылающего кабинета.
        db.exec_test_sql("DELETE FROM tutors WHERE id = 2").await.unwrap();
        announce_once(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 1);
        assert_eq!(testing::sent(&log)[0].0, testing::TUTOR_ID);

        // Отметка потреблена: третий запуск молчит.
        announce_once(&bot, &configs, &db).await.unwrap();
        assert_eq!(testing::sent(&log).len(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
