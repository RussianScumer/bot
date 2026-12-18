//! Ссылка на трансляцию или доску: одна на ученика или группу, а не на урок.
//!
//! Репетитор нажимает «🔗 Ссылка на трансляцию» или «🖼 Доска» у урока, и его следующее
//! сообщение сохраняется как ссылка ученика или группы этого урока. Как и у материалов,
//! режим «следующее сообщение» лежит в базе (`material_drafts`, вид `link` или `boardlink`).
//! Ссылку на трансляцию показывают напоминания, `/my` и карточка урока; ссылку на доску —
//! там же, а в тексте карточки её заменяет кнопка с полным адресом.

use super::flow::Screen;
use super::keyboards::button;
use super::lessons::{back_to_lesson, lesson_gone, lesson_screen};
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::models::{DraftKind, LessonDetails, Who};
use crate::service::lessons::draft_expires;
use crate::service::{Refusal, people};
use anyhow::Result;
use teloxide::{
    prelude::*,
    types::{InlineKeyboardButton, InlineKeyboardMarkup},
};

/// Какая ссылка: на трансляцию или на доску. Экраны и сохранение общие,
/// отличаются только строки, вид черновика и колонка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Stream,
    Board,
}

impl LinkKind {
    /// Заголовок экрана.
    fn heading(self) -> &'static str {
        match self {
            LinkKind::Stream => "🔗 Ссылка на трансляцию",
            LinkKind::Board => "🖼 Ссылка на доску",
        }
    }

    /// Подсказка под текущей ссылкой.
    fn hint(self) -> &'static str {
        match self {
            LinkKind::Stream => {
                "Пришлите ссылку, например https://… Она будет в каждом напоминании \
                 и в /my у ученика"
            }
            LinkKind::Board => "Пришлите ссылку, например https://…",
        }
    }

    /// Префикс карточки урока после сохранения.
    fn saved(self) -> &'static str {
        match self {
            LinkKind::Stream => "Ссылка сохранена\n",
            LinkKind::Board => "Ссылка на доску сохранена\n",
        }
    }

    /// Вид черновика, который ждёт следующее сообщение репетитора.
    fn draft(self) -> DraftKind {
        match self {
            LinkKind::Stream => DraftKind::Link,
            LinkKind::Board => DraftKind::BoardLink,
        }
    }

    /// Кнопка «Удалить ссылку».
    fn clear_action(self, lesson_id: i64) -> Action {
        match self {
            LinkKind::Stream => Action::ClearStreamLink { lesson_id },
            LinkKind::Board => Action::ClearBoardLink { lesson_id },
        }
    }

    async fn current(self, db: &Db, who: Who) -> Result<Option<String>> {
        match self {
            LinkKind::Stream => db.stream_url(who).await,
            LinkKind::Board => db.board_url(who).await,
        }
    }

    async fn set(
        self,
        db: &Db,
        who: Who,
        url: Option<&str>,
    ) -> Result<std::result::Result<Option<String>, Refusal>> {
        match self {
            LinkKind::Stream => people::set_stream_url(db, who, url).await,
            LinkKind::Board => people::set_board_url(db, who, url).await,
        }
    }

    /// Доступна ли ссылка этого вида текущему кабинету. Трансляция — как раньше;
    /// доску чужого ученика или группы кабинет не читает и не меняет.
    async fn allowed(self, db: &Db, who: Who) -> Result<bool> {
        match self {
            LinkKind::Stream => Ok(true),
            LinkKind::Board => db.can_manage_board(who).await,
        }
    }
}

/// Чья ссылка: ученика или группы урока.
pub(super) fn who_of(lesson: &LessonDetails) -> Option<Who> {
    match (lesson.student_id, lesson.group_id) {
        (Some(id), _) => Some(Who::Student(id)),
        (None, Some(id)) => Some(Who::Group(id)),
        (None, None) => None,
    }
}

/// Экран ссылки: следующее сообщение репетитора станет ссылкой.
/// Урок не проверяется на `locked`: ссылка принадлежит ученику или группе, а не уроку.
pub async fn link_screen(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    kind: LinkKind,
    notice: Option<&str>,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    let Some(who) = who_of(&lesson) else {
        return Ok(lesson_gone());
    };
    if !kind.allowed(db, who).await? {
        return Ok(lesson_gone());
    }
    db.start_draft(config.id, lesson_id, kind.draft(), draft_expires(config))
        .await?;
    let current = kind.current(db, who).await?;

    let mut lines = Vec::new();
    if let Some(notice) = notice {
        lines.push(notice.to_string());
    }
    lines.push(format!("{}: {}", kind.heading(), lesson.title));
    lines.push(match (kind, current.as_deref()) {
        (_, None) => "не задана".to_string(),
        // Длинная ссылка на доску обрезается в тексте: Telegram не принимает
        // сообщение длиннее 4096 символов. Сохранённый адрес и кнопка ниже полные.
        (LinkKind::Board, Some(url)) => display_url(url),
        // Трансляция показывает ссылку как раньше.
        (LinkKind::Stream, Some(url)) => url.to_string(),
    });
    lines.push(kind.hint().to_string());
    let mut rows = vec![vec![button("Готово", Action::MaterialsDone { lesson_id })]];
    if current.is_some() {
        // Полную ссылку на доску можно открыть, даже если в тексте она обрезана.
        if kind == LinkKind::Board
            && let Some(url) = current.as_deref()
            && let Some(button) = join_button(url, "🖼 Открыть доску")
        {
            rows.push(vec![button]);
        }
        rows.push(vec![button("Удалить ссылку", kind.clear_action(lesson_id))]);
    }
    Ok(Screen::new(
        lines.join("\n"),
        InlineKeyboardMarkup::new(rows),
    ))
}

/// «Удалить ссылку».
pub async fn clear(config: &Config, db: &Db, lesson_id: i64, kind: LinkKind) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        return Ok(lesson_gone());
    };
    let Some(who) = who_of(&lesson) else {
        return Ok(lesson_gone());
    };
    if !kind.allowed(db, who).await? {
        return Ok(lesson_gone());
    }
    // Ученика или группы может уже не быть: экран ниже покажет урок как есть.
    let _ = kind.set(db, who, None).await?;
    link_screen(config, db, lesson_id, kind, Some("Ссылка удалена")).await
}

/// Сообщение репетитора при черновике-ссылке: сохраняет его как ссылку.
/// Если это не ссылка, черновик остаётся.
pub async fn save(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    kind: LinkKind,
    msg: &Message,
) -> Result<Screen> {
    let Some(lesson) = db.lesson(lesson_id).await? else {
        db.end_draft(config.id).await?;
        return Ok(lesson_gone());
    };
    let Some(who) = who_of(&lesson) else {
        db.end_draft(config.id).await?;
        return Ok(lesson_gone());
    };
    if !kind.allowed(db, who).await? {
        db.end_draft(config.id).await?;
        return Ok(lesson_gone());
    }
    let again =
        || InlineKeyboardMarkup::new([vec![button("Готово", Action::MaterialsDone { lesson_id })]]);
    let Some(text) = msg.text() else {
        return Ok(Screen::new(people::NOT_A_LINK, again()));
    };
    match kind.set(db, who, Some(text)).await? {
        Ok(_) => {}
        Err(Refusal::NotFound(reason)) => {
            db.end_draft(config.id).await?;
            return Ok(back_to_lesson(reason, lesson_id));
        }
        Err(refusal) => return Ok(Screen::new(refusal.text(), again())),
    }
    db.end_draft(config.id).await?;
    let mut card = lesson_screen(config, db, lesson_id).await?;
    card.text = format!("{}{}", kind.saved(), card.text);
    Ok(card)
}

/// Сколько символов ссылки показывать в тексте экрана. Telegram не принимает
/// сообщение длиннее 4096 символов, а экран редактора с полной длинной ссылкой
/// не прочитать.
const MAX_URL_CHARS: usize = 256;

/// Ссылка для текста экрана: длинная обрезается, чтобы экран не упирался в лимит
/// Telegram. Сохранённый адрес и кнопки-ссылки остаются полными.
pub fn display_url(url: &str) -> String {
    if url.chars().count() <= MAX_URL_CHARS {
        return url.to_string();
    }
    let mut short: String = url.chars().take(MAX_URL_CHARS - 1).collect();
    short.push('…');
    short
}

/// Кнопка-ссылка. `None`, если сохранённая ссылка больше не разбирается:
/// плохая ссылка не должна ломать напоминание.
pub fn join_button(url: &str, label: impl Into<String>) -> Option<InlineKeyboardButton> {
    let url = people::parse_link(url)?;
    Some(InlineKeyboardButton::url(label, url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BehaviorSettings;
    use crate::models::{Student, User};
    use crate::service::{booking, now_utc};
    use chrono::NaiveDateTime;
    use std::sync::RwLock;
    use teloxide::types::InlineKeyboardButtonKind;

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-stream-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            behavior: RwLock::new(BehaviorSettings::test_default()),
            id: 1,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        }
    }

    /// Бот, который никуда не дозвонится: сообщение не доставляется сразу.
    fn bot() -> Bot {
        Bot::new("0:test").set_api_url(url::Url::parse("http://127.0.0.1:9/").unwrap())
    }

    fn tomorrow(h: u32) -> NaiveDateTime {
        config()
            .now()
            .naive_local()
            .date()
            .succ_opt()
            .unwrap()
            .and_hms_opt(h, 0, 0)
            .unwrap()
    }

    async fn student(db: &Db, id: i64, name: &str) -> Student {
        db.upsert_user(&User {
            id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
        db.add_student(id, name, None).await.unwrap()
    }

    /// Урок ученика: его id.
    async fn lesson_of(db: &Db, student: &Student, start: NaiveDateTime) -> i64 {
        booking::commit(
            &bot(),
            &config(),
            db,
            Who::Student(student.id),
            start,
            1,
            false,
        )
        .await
        .unwrap()
        .ok()
        .unwrap()
        .lessons[0]
            .id
    }

    /// Текстовое сообщение репетитора в личном чате.
    fn text_message(user_id: i64, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "message_id": 1,
            "from": {"id": user_id, "is_bot": false, "first_name": "Репетитор"},
            "chat": {"id": user_id, "type": "private", "first_name": "Репетитор"},
            "date": 0,
            "text": text,
        }))
        .unwrap()
    }

    /// Callback-кнопки экрана как пары (текст, данные).
    fn callbacks(screen: &Screen) -> Vec<(String, String)> {
        screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| match &b.kind {
                InlineKeyboardButtonKind::CallbackData(data) => Some((b.text.clone(), data.clone())),
                _ => None,
            })
            .collect()
    }

    /// URL-кнопки экрана как пары (текст, адрес).
    fn urls(screen: &Screen) -> Vec<(String, String)> {
        screen
            .keyboard
            .inline_keyboard
            .iter()
            .flatten()
            .filter_map(|b| match &b.kind {
                InlineKeyboardButtonKind::Url(url) => Some((b.text.clone(), url.to_string())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn join_button_skips_bad_link() {
        let button = join_button("https://zoom.us/j/1", "🎥 Подключиться").unwrap();
        assert_eq!(button.text, "🎥 Подключиться");
        assert!(join_button("not a link", "x").is_none());
    }

    #[test]
    fn display_url_bounds_long_link() {
        let short = "https://board.example/x";
        assert_eq!(display_url(short), short);
        let long = format!("https://board.example/{}", "a".repeat(5000));
        let shown = display_url(&long);
        assert_eq!(shown.chars().count(), MAX_URL_CHARS);
        assert!(shown.ends_with('…'));
        assert!(long.starts_with(shown.trim_end_matches('…')));
    }

    #[tokio::test]
    async fn board_link_screen_saves_and_clears() {
        let (db, path) = open("board").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;

        let screen = link_screen(&config, &db, id, LinkKind::Board, None)
            .await
            .unwrap();
        assert!(screen.text.starts_with("🖼 Ссылка на доску: Иван"));
        assert!(screen.text.contains("не задана"));
        assert_eq!(
            callbacks(&screen),
            [("Готово".to_string(), format!("mf:{id}"))]
        );
        assert!(urls(&screen).is_empty());
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::BoardLink))
        );

        // Сохранение: пробелы по краям обрезаются, карточка получает префикс, черновик закрыт.
        let saved = save(
            &config,
            &db,
            id,
            LinkKind::Board,
            &text_message(config.id, " https://board.example/x "),
        )
        .await
        .unwrap();
        assert!(saved.text.starts_with("Ссылка на доску сохранена"));
        assert_eq!(
            db.board_url(Who::Student(ivan.id)).await.unwrap().as_deref(),
            Some("https://board.example/x")
        );
        assert_eq!(db.draft(config.id, now_utc(&config)).await.unwrap(), None);

        // Экран показывает сохранённую ссылку и кнопку удаления.
        let screen = link_screen(&config, &db, id, LinkKind::Board, None)
            .await
            .unwrap();
        assert!(screen.text.contains("https://board.example/x"));
        assert_eq!(
            callbacks(&screen),
            [
                ("Готово".to_string(), format!("mf:{id}")),
                ("Удалить ссылку".to_string(), format!("bx:{id}")),
            ]
        );
        assert_eq!(
            urls(&screen),
            [("🖼 Открыть доску".to_string(), "https://board.example/x".to_string())]
        );

        // Мусор вместо ссылки: отказ, сохранённая ссылка цела, черновик жив.
        link_screen(&config, &db, id, LinkKind::Board, None)
            .await
            .unwrap();
        let refused = save(
            &config,
            &db,
            id,
            LinkKind::Board,
            &text_message(config.id, "мусор"),
        )
        .await
        .unwrap();
        assert!(refused.text.contains(people::NOT_A_LINK));
        assert_eq!(
            db.board_url(Who::Student(ivan.id)).await.unwrap().as_deref(),
            Some("https://board.example/x")
        );
        assert_eq!(
            db.draft(config.id, now_utc(&config)).await.unwrap(),
            Some((id, DraftKind::BoardLink))
        );

        // Удаление стирает колонку и показывает экран без ссылки.
        let cleared = clear(&config, &db, id, LinkKind::Board).await.unwrap();
        assert!(cleared.text.contains("Ссылка удалена"));
        assert!(cleared.text.contains("не задана"));
        assert_eq!(db.board_url(Who::Student(ivan.id)).await.unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    /// Длинная ссылка в редакторе не раздувает экран, а полный адрес открывается кнопкой.
    #[tokio::test]
    async fn board_editor_bounds_long_link_but_keeps_button() {
        let (db, path) = open("board-long").await;
        let config = config();
        let ivan = student(&db, 1, "Иван").await;
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let url = format!("https://board.example/{}", "a".repeat(5000));
        assert!(
            db.set_board_url(Who::Student(ivan.id), Some(&url))
                .await
                .unwrap()
        );

        let screen = link_screen(&config, &db, id, LinkKind::Board, None)
            .await
            .unwrap();
        assert!(screen.text.chars().count() < 4096);
        assert!(screen.text.contains(&display_url(&url)));
        assert!(!screen.text.contains(&url));
        assert_eq!(
            urls(&screen),
            [("🖼 Открыть доску".to_string(), url.clone())]
        );

        // Подтверждение сохранения добавляет префикс, но в карточке ссылки нет:
        // даже с префиксом текст далёк от лимита Telegram.
        let saved = save(
            &config,
            &db,
            id,
            LinkKind::Board,
            &text_message(config.id, &url),
        )
        .await
        .unwrap();
        assert!(saved.text.starts_with("Ссылка на доску сохранена"));
        assert!(saved.text.chars().count() < 4096);
        assert!(!saved.text.contains(&url));
        assert!(!saved.text.contains(&display_url(&url)));
        assert_eq!(
            urls(&saved),
            [("🖼 Открыть доску".to_string(), url.clone())]
        );
        assert_eq!(db.board_url(Who::Student(ivan.id)).await.unwrap(), Some(url));
        let _ = std::fs::remove_file(&path);
    }

    /// Чужой кабинет не открывает, не меняет и не стирает ссылку на доску.
    #[tokio::test]
    async fn board_link_refused_for_foreign_tutor() {
        let (db, path) = open("board-foreign").await;
        db.bootstrap_owner(1).await.unwrap();
        let ivan = student(&db, 10, "Иван").await;
        // Второй вызов назначает владельца строкам, созданным после старта.
        db.bootstrap_owner(1).await.unwrap();
        let id = lesson_of(&db, &ivan, tomorrow(11)).await;
        let url = "https://board.example/ivan";
        assert!(
            db.set_board_url(Who::Student(ivan.id), Some(url))
                .await
                .unwrap()
        );

        let foreign = db.scoped(999);
        let mut foreign_config = config();
        foreign_config.id = 999;
        let screen = link_screen(&foreign_config, &foreign, id, LinkKind::Board, None)
            .await
            .unwrap();
        assert_eq!(screen.text, "Урок не найден");
        assert_eq!(
            foreign
                .draft(999, now_utc(&foreign_config))
                .await
                .unwrap(),
            None
        );
        assert_eq!(foreign.board_url(Who::Student(ivan.id)).await.unwrap(), None);

        let saved = save(
            &foreign_config,
            &foreign,
            id,
            LinkKind::Board,
            &text_message(999, "https://board.example/evil"),
        )
        .await
        .unwrap();
        assert_eq!(saved.text, "Урок не найден");
        let cleared = clear(&foreign_config, &foreign, id, LinkKind::Board)
            .await
            .unwrap();
        assert_eq!(cleared.text, "Урок не найден");
        assert_eq!(
            db.board_url(Who::Student(ivan.id)).await.unwrap().as_deref(),
            Some(url)
        );

        // Свой кабинет продолжает открывать экран ссылки.
        let own = db.scoped(1);
        let screen = link_screen(&config(), &own, id, LinkKind::Board, None)
            .await
            .unwrap();
        assert!(screen.text.starts_with("🖼 Ссылка на доску: Иван"));
        let _ = std::fs::remove_file(&path);
    }
}