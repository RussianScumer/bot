//! Напоминания ученику и репетитору перед уроком: за сроки из `REMINDER_MINUTES`.
//!
//! Раз в минуту бот смотрит ближайшие уроки и отправляет самое близкое к уроку
//! напоминание, которое ещё не уходило. Что отправлено, хранится в базе, поэтому
//! после перезапуска напоминания не дублируются, а пропущенные за время простоя
//! сводятся к одному, самому свежему.

use crate::bot::keyboards::button;
use crate::bot::stream;
use crate::callback::Action;
use crate::config::Config;
use crate::db::Db;
use crate::{notify, text};
use anyhow::Result;
use chrono::{NaiveDateTime, TimeDelta, Utc};
use std::{sync::Arc, time::Duration};
use teloxide::{prelude::*, types::InlineKeyboardMarkup};
use tokio::time::MissedTickBehavior;

const CHECK_EVERY: Duration = Duration::from_secs(60);

/// Фоновая задача, работает, пока работает бот.
pub async fn run(bot: Bot, config: Arc<Config>, db: Db) {
    let mut tick = tokio::time::interval(CHECK_EVERY);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        if let Err(err) = send_due(&bot, &config, &db).await {
            log::error!("Не удалось разослать напоминания: {err:#}");
        }
    }
}

async fn send_due(bot: &Bot, config: &Config, db: &Db) -> Result<()> {
    let behavior = config.behavior();
    let Some(&longest) = behavior.reminders.last() else {
        return Ok(());
    };
    let now = behavior.now();
    let now_utc = now.with_timezone(&Utc);
    let lessons = db
        .upcoming_lessons(now_utc, now_utc + TimeDelta::minutes(longest as i64))
        .await?;

    for lesson in lessons {
        let left = lesson.starts_at - now_utc;
        let Some(due) = due_reminder(&behavior.reminders, left, lesson.sent_min) else {
            continue;
        };
        // Сначала отметка, потом отправка: если база недоступна, лучше не отправить,
        // чем слать одно и то же напоминание каждую минуту.
        db.mark_reminded(lesson.lesson_id, due).await?;
        let start = lesson
            .starts_at
            .with_timezone(&behavior.timezone)
            .naive_local();
        let when = when_text(now.naive_local(), start);
        // Материалы уходят с первым напоминанием, а добавленные позже — со следующим.
        // Как и напоминание, сначала отметка, потом отправка.
        let materials = db.unsent_materials(lesson.lesson_id).await?;
        let attached = match materials.last() {
            Some(last) => {
                db.mark_materials_sent(lesson.lesson_id, last.id).await?;
                "\nМатериалы к уроку ниже"
            }
            None => "",
        };
        // Каждому своё сообщение: недошедшее одному не мешает другому.
        let student = format!("Напоминание: урок {when}{attached}");
        for user_id in db.lesson_recipients(lesson.lesson_id).await? {
            let keyboard = student_keyboard(lesson.lesson_id, lesson.stream_url.as_deref());
            if notify::send_with(bot, user_id, student.clone(), keyboard).await {
                notify::send_materials(bot, &config.uploads_dir, user_id, &materials).await;
            }
        }
        let tutor = format!("Напоминание: {}, урок {when}{attached}", lesson.title);
        let keyboard = tutor_keyboard(lesson.lesson_id, lesson.stream_url.as_deref());
        if notify::send_with(bot, config.id, tutor, keyboard).await {
            notify::send_materials(bot, &config.uploads_dir, config.id, &materials).await;
        }
    }
    Ok(())
}

const JOIN_LABEL: &str = "🎥 Подключиться";

/// Кнопки под напоминанием ученику: сразу сказать репетитору, что не придёт,
/// и (если ссылка задана) подключиться к трансляции.
fn student_keyboard(lesson_id: i64, stream_url: Option<&str>) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button(
        "Не смогу прийти",
        Action::CantCome { lesson_id },
    )]];
    rows.extend(join_row(stream_url));
    InlineKeyboardMarkup::new(rows)
}

/// Кнопки под напоминанием репетитору: карточка урока и ссылка на трансляцию.
fn tutor_keyboard(lesson_id: i64, stream_url: Option<&str>) -> InlineKeyboardMarkup {
    let mut rows = vec![vec![button(
        "Открыть урок",
        Action::OpenLesson { lesson_id },
    )]];
    rows.extend(join_row(stream_url));
    InlineKeyboardMarkup::new(rows)
}

fn join_row(stream_url: Option<&str>) -> Option<Vec<teloxide::types::InlineKeyboardButton>> {
    stream::join_button(stream_url?, JOIN_LABEL).map(|b| vec![b])
}

/// Какое напоминание отправить, если до урока осталось `left`: самое близкое к уроку
/// из `reminders` (минуты по возрастанию), в чьё окно урок уже попал. `None`, если
/// урок ещё не попал ни в одно окно или это напоминание (или более близкое) уже ушло.
fn due_reminder(reminders: &[u64], left: TimeDelta, sent_min: Option<i64>) -> Option<u64> {
    let due = *reminders
        .iter()
        .find(|&&minutes| left <= TimeDelta::minutes(minutes as i64))?;
    match sent_min {
        Some(sent) if sent <= due as i64 => None,
        _ => Some(due),
    }
}

/// Когда урок: «через 5 минут, в 17:00», «завтра в 17:00», «вторник, 3.11 в 17:00».
fn when_text(now: NaiveDateTime, start: NaiveDateTime) -> String {
    // Проверка раз в минуту, поэтому округляем вверх: за 4 мин 30 с — «через 5 минут».
    let minutes = ((start - now).num_seconds() + 59) / 60;
    if minutes < 60 {
        let left = text::count(minutes as usize, ["минуту", "минуты", "минут"]);
        return format!("через {left}, в {}", text::time(start));
    }
    let days = (start.date() - now.date()).num_days();
    match days {
        0 => format!("сегодня в {}", text::time(start)),
        1 => format!("завтра в {}", text::time(start)),
        _ => text::moment(start),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use teloxide::types::InlineKeyboardButtonKind;

    const REMINDERS: [u64; 3] = [5, 30, 1440];

    fn due(left_minutes: i64, sent_min: Option<i64>) -> Option<u64> {
        due_reminder(&REMINDERS, TimeDelta::minutes(left_minutes), sent_min)
    }

    #[test]
    fn each_reminder_fires_once_in_its_window() {
        // Больше суток: рано.
        assert_eq!(due(1441, None), None);
        // Сутки: напоминание за сутки, потом до окна 30 минут тишина.
        assert_eq!(due(1440, None), Some(1440));
        assert_eq!(due(600, Some(1440)), None);
        assert_eq!(due(31, Some(1440)), None);
        // 30 минут, потом 5.
        assert_eq!(due(30, Some(1440)), Some(30));
        assert_eq!(due(10, Some(30)), None);
        assert_eq!(due(5, Some(30)), Some(5));
        assert_eq!(due(1, Some(5)), None);
    }

    #[test]
    fn missed_reminders_collapse_into_the_closest_one() {
        // Урок записан за 20 минут или бот лежал: только «за 30», без «за сутки».
        assert_eq!(due(20, None), Some(30));
        // Бот лежал с суточного напоминания до последних минут.
        assert_eq!(due(3, Some(1440)), Some(5));
    }

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn texts() {
        let start = dt("2026-11-03 17:00:00");
        assert_eq!(
            when_text(dt("2026-11-03 16:55:00"), start),
            "через 5 минут, в 17:00"
        );
        assert_eq!(
            when_text(dt("2026-11-03 16:55:30"), start),
            "через 5 минут, в 17:00"
        );
        assert_eq!(
            when_text(dt("2026-11-03 16:30:00"), start),
            "через 30 минут, в 17:00"
        );
        assert_eq!(
            when_text(dt("2026-11-03 09:00:00"), start),
            "сегодня в 17:00"
        );
        assert_eq!(
            when_text(dt("2026-11-02 17:00:00"), start),
            "завтра в 17:00"
        );
        assert_eq!(
            when_text(dt("2026-10-31 17:00:00"), start),
            "вторник, 3.11 в 17:00"
        );
    }

    /// Кнопки по рядам как пары (текст, callback data).
    fn buttons(keyboard: InlineKeyboardMarkup) -> Vec<Vec<(String, String)>> {
        keyboard
            .inline_keyboard
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|b| match b.kind {
                        InlineKeyboardButtonKind::CallbackData(data) => (b.text, data),
                        InlineKeyboardButtonKind::Url(url) => (b.text, url.to_string()),
                        _ => panic!("не callback-кнопка и не ссылка"),
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn reminder_buttons() {
        assert_eq!(
            buttons(student_keyboard(42, None)),
            vec![vec![("Не смогу прийти".to_string(), "nc:42".to_string())]]
        );
        assert_eq!(
            buttons(tutor_keyboard(42, None)),
            vec![vec![("Открыть урок".to_string(), "ls:42".to_string())]]
        );
    }

    #[test]
    fn stream_link_adds_a_url_button() {
        let join = vec![(
            "🎥 Подключиться".to_string(),
            "https://zoom.us/j/1".to_string(),
        )];
        let url = Some("https://zoom.us/j/1");
        let student = buttons(student_keyboard(42, url));
        assert_eq!(student.len(), 2);
        assert_eq!(student[1], join);
        let tutor = buttons(tutor_keyboard(42, url));
        assert_eq!(tutor.len(), 2);
        assert_eq!(tutor[1], join);
        // Испорченная ссылка не ломает напоминание.
        assert_eq!(buttons(student_keyboard(42, Some("мусор"))).len(), 1);
    }
}
