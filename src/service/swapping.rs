//! Обмен местами двух уроков: выбранный встаёт на время другого, а тот — на его
//! старое время, и каждый сохраняет свою длительность.
//!
//! Меняется всегда одно срабатывание, серия целиком в обмене не участвует. Каждый
//! обменённый урок выходит из своей серии (`series_id` становится `NULL`) — как и
//! урок, перенесённый отдельно от серии в [`super::moving`]: на новом месте он
//! ритм серии уже не держит, а остался бы в ней — следующий перенос серии увёз
//! бы его туда, где его никто не ждёт. Отдельной отмены нет: чтобы вернуть
//! время, репетитор повторяет тот же обмен, и уроки меняются местами обратно.

use super::{Refusal, local_busy_lessons, locked, moving, to_utc};
use crate::config::Config;
use crate::db::{Db, LessonMove, Moving};
use crate::models::LessonDetails;
use crate::schedule::{Interval, Move, check_moves};
use crate::{notify, text};
use anyhow::Result;
use chrono::{NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use std::collections::{HashMap, HashSet};
use teloxide::prelude::*;

/// Пара уроков, которые меняются местами: выбранный первым.
pub struct Pair {
    /// A — урок, который переносит репетитор.
    pub lesson: LessonDetails,
    /// B — урок, стоящий на выбранном времени.
    pub other: LessonDetails,
    /// Ноги обмена, A первой.
    pub moves: [Move; 2],
}

/// Итог обмена.
pub struct Swap {
    pub pair: Pair,
    /// Строка вида «Маша: вт 11.11 17:00 → вт 11.11 18:00; Пётр: ...».
    pub summary: String,
    /// Сообщение дошло обоим ученикам.
    pub delivered: bool,
}

impl Swap {
    /// Сообщение репетитору об успехе, как его показывает бот.
    pub fn done_text(&self) -> String {
        let mut done = format!("Уроки поменялись местами. {}", self.summary);
        if !self.delivered {
            done.push_str("\nУченику сообщение не доставлено");
        }
        done
    }
}

/// День из списка для переноса: свободные начала и начала, где возможен обмен.
pub struct DaySlots {
    pub day: NaiveDate,
    pub free: Vec<NaiveDateTime>,
    /// (начало, урок B) — занятые начала, на которых стоит пригодный для обмена урок.
    pub swaps: Vec<(NaiveDateTime, LessonDetails)>,
}

/// Урок, стоящий на `start`: активный чужой урок, интервал которого содержит `start`
/// (`b.start <= start < b.end`). `None` — время свободно.
fn occupant(
    a_id: i64,
    start: NaiveDateTime,
    busy: &[(i64, Interval<NaiveDateTime>)],
) -> Option<i64> {
    busy.iter()
        .find(|(id, b)| *id != a_id && b.start <= start && start < b.end)
        .map(|(id, _)| *id)
}

/// Правила 5-7 для найденной пары. `busy` — полное занятое время вместе с A и B
/// на старых местах.
fn check_pair(
    config: &Config,
    a: &LessonDetails,
    other: &LessonDetails,
    start: NaiveDateTime,
    busy: &[(i64, Interval<NaiveDateTime>)],
) -> Result<Result<Pair, Refusal>> {
    if other.group_id.is_some() {
        return Ok(Err(Refusal::Invalid(
            "Групповые уроки в обмене не участвуют".to_string(),
        )));
    }
    if other.student_id == a.student_id {
        return Ok(Err(Refusal::Invalid(
            "Это уроки одного ученика".to_string(),
        )));
    }
    // `busy_lessons` фильтрует отменённые, но не начавшиеся: уже идущий урок
    // мог попасть в список, а меняться с ним нельзя.
    if let Some(reason) = locked(config, other) {
        return Ok(Err(Refusal::Invalid(reason.to_string())));
    }
    // Длительность каждая нога сохраняет свою: A едет на `start`, B — на стартовое
    // время A. Старые места A и B в `busy` остаются — `check_moves` снимает только
    // id из `moves`, и это ровно семантика обмена: нога, не вставшая на занятое
    // время, остаётся на старом месте и затыкает вторую.
    let a_start = config.local(a.starts_at);
    let moves = [
        Move {
            lesson_id: a.id,
            from: Interval::new(a_start, config.local(a.ends_at)),
            to: Interval::new(start, start + (a.ends_at - a.starts_at)),
        },
        Move {
            lesson_id: other.id,
            from: Interval::new(config.local(other.starts_at), config.local(other.ends_at)),
            to: Interval::new(a_start, a_start + (other.ends_at - other.starts_at)),
        },
    ];
    let check = check_moves(&moves, busy);
    if !check.taken.is_empty() {
        return Ok(Err(Refusal::Invalid(
            "После обмена время перекроется с другим уроком".to_string(),
        )));
    }
    Ok(Ok(Pair {
        lesson: a.clone(),
        other: other.clone(),
        moves,
    }))
}

/// Собирает пару для обмена: проверки правил 1-4 и `check_pair`. В `Err` — отказ.
pub async fn prepare(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    start: NaiveDateTime,
) -> Result<Result<Pair, Refusal>> {
    // Обмен всегда про одно срабатывание: серия не переносится целиком.
    let a = match moving::target(config, db, lesson_id, false).await? {
        Ok(target) => target.lesson,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let current = config.local(a.starts_at);
    // Сюда же попадает повторное нажатие: урок уже стоит на выбранном времени.
    if start == current {
        return Ok(Err(Refusal::Locked("Урок уже в это время")));
    }
    if start < config.now().naive_local() {
        return Ok(Err(Refusal::Invalid("Это время уже прошло".to_string())));
    }
    // Занятое время должно покрыть обе ноги: B садится на старое место A.
    let from = start.min(current);
    let to = (start + (a.ends_at - a.starts_at)).max(config.local(a.ends_at));
    let busy = local_busy_lessons(config, db, from, to).await?;
    let Some(b_id) = occupant(a.id, start, &busy) else {
        return Ok(Err(Refusal::Invalid(
            "Это время свободно, меняться не с чем".to_string(),
        )));
    };
    let Some(other) = db.lesson(b_id).await? else {
        return Ok(Err(Refusal::NotFound("Урок не найден")));
    };
    check_pair(config, &a, &other, start, &busy)
}

/// Меняет уроки местами и уведомляет обоих учеников. Всё перечитывается заново:
/// кнопка могла пролежать долго, а повторное нажатие ловит оптимистическая
/// блокировка в `Db::move_lessons`.
pub async fn commit(
    bot: &Bot,
    config: &Config,
    db: &Db,
    lesson_id: i64,
    start: NaiveDateTime,
) -> Result<Result<Swap, Refusal>> {
    let pair = match prepare(config, db, lesson_id, start).await? {
        Ok(pair) => pair,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let [a_move, b_move] = pair.moves;
    let a = &pair.lesson;
    let b = &pair.other;
    // Урок, уехавший от серии, из неё выходит — то же правило, что в `moving::commit`.
    let regroup: Vec<_> = [a, b]
        .into_iter()
        .filter(|l| l.series_id.is_some())
        .map(|l| (l.id, None))
        .collect();
    // Старое начало — из базы как есть, не из местного времени: обратный перевод
    // при переводе часов промахнулся бы (см. `moving::write`).
    let utc_moves = [(a.starts_at, a_move), (b.starts_at, b_move)]
        .map(|(stored, m)| {
            Some(LessonMove {
                lesson_id: m.lesson_id,
                from: stored,
                to: to_utc(config, m.to)?,
            })
        })
        .into_iter()
        .collect::<Option<Vec<_>>>();
    let Some(moves) = utc_moves else {
        return Ok(Err(Refusal::Invalid(
            "Такого времени нет из-за перевода часов".to_string(),
        )));
    };
    // Одна транзакция на обе ноги: `move_lessons` меняет их вместе или ничего.
    match db.move_lessons(&moves, &regroup).await? {
        Moving::Conflicts(_) => return Ok(Err(Refusal::Changed)),
        Moving::Stale => {
            return Ok(Err(Refusal::Locked("Урок уже перенесён или отменён")));
        }
        Moving::Moved => {}
    }

    let summary = format!(
        "{}: {}; {}: {}",
        a.title,
        text::lesson_move(a_move.from.start, a_move.to.start),
        b.title,
        text::lesson_move(b_move.from.start, b_move.to.start),
    );
    // Каждый ученик получает одно сообщение с wording обычного переноса.
    let notice = |m: &Move| {
        format!(
            "Урок перенесён: {}",
            text::lesson_move(m.from.start, m.to.start)
        )
    };
    let a_sent = notify::send_all(bot, &db.lesson_recipients(a.id).await?, &notice(&a_move)).await;
    let b_sent = notify::send_all(bot, &db.lesson_recipients(b.id).await?, &notice(&b_move)).await;
    Ok(Ok(Swap {
        pair,
        summary,
        delivered: a_sent && b_sent,
    }))
}

/// Дни из `days` дней начиная с `from`: куда выбранный урок можно перенести
/// (`free`) и с какими уроками его можно поменять местами (`swaps`).
/// Дни, где оба списка пусты, в результат не попадают.
pub async fn days(
    config: &Config,
    db: &Db,
    lesson_id: i64,
    whole_series: bool,
    from: NaiveDate,
    days: u32,
) -> Result<Result<(moving::Target, Vec<DaySlots>), Refusal>> {
    let target = match moving::target(config, db, lesson_id, whole_series).await? {
        Ok(target) => target,
        Err(refusal) => return Ok(Err(refusal)),
    };
    let now = config.now().naive_local();
    let current = target.start(config);
    // Одно занятое время на весь список, окно шире самого списка: обратная нога
    // ставит B на старое место A (правило 3), и третий урок там должен быть виден,
    // даже если день A вне запрашиваемого диапазона.
    let a_day = current.date();
    let from_w = from.min(a_day);
    let to_w = (from + TimeDelta::days(days as i64)).max(a_day + TimeDelta::days(2));
    let busy = local_busy_lessons(
        config,
        db,
        from_w.and_time(NaiveTime::MIN),
        // Конец окна — полночь после `to_w` (у chrono нет публичного `NaiveTime::MAX`);
        // граница запроса не включительна, так что лишнего не берём.
        (to_w + TimeDelta::days(1)).and_time(NaiveTime::MIN),
    )
    .await?;
    // Занятое время без самих переносимых уроков — как `moving::others_busy`,
    // но выведенное из этой же загрузки, без второго запроса.
    let moving_ids: HashSet<i64> = target.lessons.iter().map(|l| l.id).collect();
    let others: Vec<_> = busy
        .iter()
        .filter(|(id, _)| !moving_ids.contains(id))
        .map(|(_, time)| *time)
        .collect();
    // `Target::minutes` приватен: длительность выбранного урока считается здесь.
    let minutes = (target.lesson.ends_at - target.lesson.starts_at)
        .num_minutes()
        .max(0) as u64;
    // Один occupant держит несколько кандидатов (двухчасовой урок занят и на 18:00,
    // и на 19:00), поэтому его строка грузится через кэш один раз.
    let mut cache: HashMap<i64, Option<LessonDetails>> = HashMap::new();
    let mut list = Vec::new();
    for day in from.iter_days().take(days as usize) {
        let free = moving::free_starts(config, &target, day, &others, now);
        let mut swaps = Vec::new();
        // При переносе серии обмена нет: меняется всегда одно срабатывание.
        if !whole_series {
            let (_, taken) = super::day_slots_split(config, minutes, day, &others, now);
            for c in taken {
                let start = day.and_time(c.start);
                if start == current {
                    continue;
                }
                let Some(b_id) = occupant(target.lesson.id, start, &busy) else {
                    continue;
                };
                if !cache.contains_key(&b_id) {
                    cache.insert(b_id, db.lesson(b_id).await?);
                }
                let Some(other) = cache[&b_id].as_ref() else {
                    continue;
                };
                // Список предлагает ровно то, что примет `commit`: отказ — тихо мимо.
                if let Ok(Ok(pair)) = check_pair(config, &target.lesson, other, start, &busy) {
                    swaps.push((start, pair.other));
                }
            }
        }
        if !free.is_empty() || !swaps.is_empty() {
            list.push(DaySlots { day, free, swaps });
        }
    }
    Ok(Ok((target, list)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Booking;
    use crate::models::{User, Who};
    use crate::service::booking;
    use chrono::{DateTime, Utc};

    async fn open(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-swap-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    fn config() -> Config {
        Config {
            id: 1,
            digest_time: None,
            timezone: chrono_tz::UTC,
            reminders: Vec::new(),
            payment_reminders: Vec::new(),
            homework_reminders: Vec::new(),
            day_start: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            day_end: NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            step_minutes: 60,
            lesson_minutes: 60,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: std::path::PathBuf::new(),
            uploads_dir: std::path::PathBuf::new(),
            fcm_service_account: None,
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

    async fn student(db: &Db, id: i64, name: &str) -> crate::models::Student {
        db.upsert_user(&User {
            id,
            username: None,
            name: name.to_string(),
        })
        .await
        .unwrap();
        db.add_student(id, name, None).await.unwrap()
    }

    /// Урок ученика или группы в нужное время; возвращает id.
    async fn book(db: &Db, who: Who, start: NaiveDateTime) -> i64 {
        booking::commit(&bot(), &config(), db, who, start, 1, false)
            .await
            .unwrap()
            .ok()
            .unwrap()
            .lessons[0]
            .id
    }

    /// Серия из `weeks` уроков; возвращает id по порядку.
    async fn series(db: &Db, who: Who, start: NaiveDateTime, weeks: u32) -> Vec<i64> {
        booking::commit(&bot(), &config(), db, who, start, weeks, false)
            .await
            .unwrap()
            .ok()
            .unwrap()
            .lessons
            .iter()
            .map(|l| l.id)
            .collect()
    }

    /// Урок произвольной длины мимо сетки (для проверки `locked(other)` и третьих уроков).
    async fn insert(db: &Db, who: Who, start: DateTime<Utc>, end: DateTime<Utc>) -> i64 {
        match db
            .add_lessons(who, &[Interval::new(start, end)])
            .await
            .unwrap()
        {
            Booking::Added(lessons) => lessons[0].id,
            Booking::Conflicts(_) => panic!("урок не влезает в свободное время"),
        }
    }

    #[tokio::test]
    async fn prepare_refuses_without_a_partner() {
        let (db, path) = open("prepare").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(10)).await;

        let refusal = |r: Result<Result<Pair, Refusal>>| r.unwrap().err().unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, a + 100, tomorrow(11)).await),
            Refusal::NotFound("Урок не найден")
        );
        assert_eq!(
            refusal(prepare(&config, &db, a, tomorrow(10)).await),
            Refusal::Locked("Урок уже в это время")
        );
        let past = config.now().naive_local() - TimeDelta::hours(1);
        assert_eq!(
            refusal(prepare(&config, &db, a, past).await),
            Refusal::Invalid("Это время уже прошло".to_string())
        );
        assert_eq!(
            refusal(prepare(&config, &db, a, tomorrow(13)).await),
            Refusal::Invalid("Это время свободно, меняться не с чем".to_string())
        );
        db.cancel_lesson(a).await.unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, a, tomorrow(11)).await),
            Refusal::Locked("Урок отменён")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn prepare_refuses_group_and_same_student_occupants() {
        let (db, path) = open("occupants").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(10)).await;
        let group = db.upsert_group("Python").await.unwrap();
        book(&db, Who::Group(group.id), tomorrow(12)).await;
        book(&db, Who::Student(masha.id), tomorrow(14)).await;

        let refusal = |r: Result<Result<Pair, Refusal>>| r.unwrap().err().unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, a, tomorrow(12)).await),
            Refusal::Invalid("Групповые уроки в обмене не участвуют".to_string())
        );
        assert_eq!(
            refusal(prepare(&config, &db, a, tomorrow(14)).await),
            Refusal::Invalid("Это уроки одного ученика".to_string())
        );
        // Двухчасовой урок Петра уже начался: `busy_lessons` его отдаёт, но
        // меняться с начавшимся нельзя.
        let now = crate::service::now_utc(&config);
        insert(
            &db,
            Who::Student(petr.id),
            now - TimeDelta::minutes(30),
            now + TimeDelta::minutes(90),
        )
        .await;
        let start = now.naive_utc() + TimeDelta::minutes(45);
        assert_eq!(
            refusal(prepare(&config, &db, a, start).await),
            Refusal::Invalid("Урок уже прошёл".to_string())
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn prepare_refuses_when_a_third_lesson_blocks_a_leg() {
        let (db, path) = open("third").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan = student(&db, 3, "Иван").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(17)).await;
        // Пётр стоит 19:00–21:00, между уроками дыра 18:00–19:00: третий урок,
        // перекрывающий ногу, должен попасть именно в неё — на занятое место
        // база его бы не приняла.
        let b = insert(
            &db,
            Who::Student(petr.id),
            tomorrow(19).and_utc(),
            tomorrow(21).and_utc(),
        )
        .await;

        // 18:00–18:30 перекрывает только обратную ногу B → [17:00,19:00),
        // но фиксированная точка `check_moves` оставляет занятыми обе ноги.
        let c = insert(
            &db,
            Who::Student(ivan.id),
            tomorrow(18).and_utc(),
            (tomorrow(18) + TimeDelta::minutes(30)).and_utc(),
        )
        .await;
        let refusal = |r: Result<Result<Pair, Refusal>>| r.unwrap().err().unwrap();
        assert_eq!(
            refusal(prepare(&config, &db, a, tomorrow(19)).await),
            Refusal::Invalid("После обмена время перекроется с другим уроком".to_string())
        );
        db.cancel_lesson(c).await.unwrap();
        let pair = prepare(&config, &db, a, tomorrow(19))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(pair.moves[0].lesson_id, a);
        assert_eq!(pair.moves[0].to, Interval::new(tomorrow(19), tomorrow(20)));
        assert_eq!(pair.moves[1].lesson_id, b);
        assert_eq!(pair.moves[1].to, Interval::new(tomorrow(17), tomorrow(19)));
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_swaps_both_and_notifies() {
        let (db, path) = open("commit").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(17)).await;
        let b = book(&db, Who::Student(petr.id), tomorrow(18)).await;

        let swap = commit(&bot(), &config, &db, a, tomorrow(18))
            .await
            .unwrap()
            .ok()
            .unwrap();
        let ma = db.lesson(a).await.unwrap().unwrap();
        let mb = db.lesson(b).await.unwrap().unwrap();
        assert_eq!(ma.starts_at, tomorrow(18).and_utc());
        assert_eq!(ma.ends_at, tomorrow(19).and_utc());
        assert_eq!(mb.starts_at, tomorrow(17).and_utc());
        assert_eq!(mb.ends_at, tomorrow(18).and_utc());
        assert!(!swap.delivered);
        assert_eq!(
            swap.summary,
            format!(
                "Маша: {}; Пётр: {}",
                text::lesson_move(tomorrow(17), tomorrow(18)),
                text::lesson_move(tomorrow(18), tomorrow(17)),
            )
        );
        assert_eq!(
            swap.done_text(),
            format!(
                "Уроки поменялись местами. {}\nУченику сообщение не доставлено",
                swap.summary
            )
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_exits_both_series() {
        let (db, path) = open("series").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let ms = series(&db, Who::Student(masha.id), tomorrow(17), 2).await;
        let ps = series(&db, Who::Student(petr.id), tomorrow(18), 2).await;

        commit(&bot(), &config, &db, ms[0], tomorrow(18))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(db.lesson(ms[0]).await.unwrap().unwrap().series_id, None);
        assert_eq!(db.lesson(ps[0]).await.unwrap().unwrap().series_id, None);
        // Остальные уроки серий остаются в них.
        assert_eq!(
            db.lesson(ms[1]).await.unwrap().unwrap().series_id,
            Some(ms[0])
        );
        assert_eq!(
            db.lesson(ps[1]).await.unwrap().unwrap().series_id,
            Some(ps[0])
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn commit_refuses_second_tap_and_swaps_back() {
        let (db, path) = open("again").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(17)).await;
        let b = book(&db, Who::Student(petr.id), tomorrow(18)).await;
        commit(&bot(), &config, &db, a, tomorrow(18))
            .await
            .unwrap()
            .ok()
            .unwrap();

        // Повторное нажатие: A уже стоит на выбранном времени — правило 2.
        let again = commit(&bot(), &config, &db, a, tomorrow(18)).await.unwrap();
        assert_eq!(again.err(), Some(Refusal::Locked("Урок уже в это время")));
        // Тот же обмен повторно меняет уроки обратно — документированный путь отмены.
        commit(&bot(), &config, &db, a, tomorrow(17))
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert_eq!(
            db.lesson(a).await.unwrap().unwrap().starts_at,
            tomorrow(17).and_utc()
        );
        assert_eq!(
            db.lesson(b).await.unwrap().unwrap().starts_at,
            tomorrow(18).and_utc()
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn days_lists_swappable_starts() {
        let (db, path) = open("days").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(17)).await;
        let b = book(&db, Who::Student(petr.id), tomorrow(18)).await;
        let group = db.upsert_group("Python").await.unwrap();
        book(&db, Who::Group(group.id), tomorrow(19)).await;
        let today = config.now().naive_local().date();

        let (_, list) = days(&config, &db, a, false, today, 14)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let day = tomorrow(17).date();
        let slots = list.iter().find(|d| d.day == day).unwrap();
        // 17:00 — своё время, отсечённое из свободных; 18:00 — занято и пригодно
        // для обмена; 19:00 — групповой урок, он ни в одном списке.
        assert!(!slots.free.contains(&tomorrow(17)));
        assert!(!slots.free.contains(&tomorrow(18)));
        assert!(!slots.free.contains(&tomorrow(19)));
        assert_eq!(slots.swaps.len(), 1);
        assert_eq!(slots.swaps[0].0, tomorrow(18));
        assert_eq!(slots.swaps[0].1.id, b);
        assert_eq!(slots.swaps[0].1.title, "Пётр");
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn days_widens_window_for_reverse_leg() {
        let (db, path) = open("widened").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let ivan = student(&db, 3, "Иван").await;
        // A стоит через два дня от начала списка: его день вне запрошенного
        // диапазона, но обратная нога ставит B именно туда.
        let a = book(
            &db,
            Who::Student(masha.id),
            tomorrow(17) + TimeDelta::days(2),
        )
        .await;
        let b = insert(
            &db,
            Who::Student(petr.id),
            tomorrow(18).and_utc(),
            (tomorrow(18) + TimeDelta::hours(2)).and_utc(),
        )
        .await;
        // 18:00–18:30 на дне A: перекрывает место, куда сел бы двухчасовой B.
        let c = insert(
            &db,
            Who::Student(ivan.id),
            (tomorrow(17) + TimeDelta::days(2) + TimeDelta::hours(1)).and_utc(),
            (tomorrow(17) + TimeDelta::days(2) + TimeDelta::hours(1) + TimeDelta::minutes(30))
                .and_utc(),
        )
        .await;
        let from = tomorrow(17).date();

        let (_, list) = days(&config, &db, a, false, from, 2)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let slots = list.iter().find(|d| d.day == from).unwrap();
        assert!(
            slots.swaps.iter().all(|(start, _)| *start != tomorrow(18)),
            "обмен с B открыт, хотя его обратная нога перекрыта"
        );

        db.cancel_lesson(c).await.unwrap();
        let (_, list) = days(&config, &db, a, false, from, 2)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let slots = list.iter().find(|d| d.day == from).unwrap();
        assert!(
            slots
                .swaps
                .iter()
                .any(|(start, other)| *start == tomorrow(18) && other.id == b)
        );
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn days_whole_series_has_no_swaps() {
        let (db, path) = open("whole").await;
        let config = config();
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let ms = series(&db, Who::Student(masha.id), tomorrow(10), 3).await;
        book(&db, Who::Student(petr.id), tomorrow(17)).await;
        let today = config.now().naive_local().date();

        let (_, list) = days(&config, &db, ms[0], true, today, 14)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(!list.is_empty());
        assert!(list.iter().all(|d| d.swaps.is_empty()));
        // Свободная половина совпадает с `moving::free_days` на тех же аргументах:
        // этот список ничего в прежнем поведении не меняет.
        let (_, free_days) = moving::free_days(&config, &db, ms[0], true, today, 14)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let ours: Vec<_> = list.iter().map(|d| (d.day, d.free.clone())).collect();
        assert_eq!(ours, free_days);
        let _ = std::fs::remove_file(&path);
    }

    /// Свободная половина `days` при `whole_series = false` обязана совпадать с
    /// `moving::free_days` поэлементно: обмены добавляются к списку, но не
    /// сдвигают ни одного свободного старта.
    #[tokio::test]
    async fn days_free_half_matches_moving_free_days() {
        let (db, path) = open("parity").await;
        let mut config = config();
        // Шаг 30, как в `moving::free_days_ignores_own_time`: выбранный урок
        // 10:00–11:00, чужой 12:00–13:00. Кандидат 11:30 пересекает Петра, но
        // начинается раньше него — выпадает из обеих половин; 10:30 пересекает
        // сам выбранный урок и обязан остаться свободным.
        config.step_minutes = 30;
        let masha = student(&db, 1, "Маша").await;
        let petr = student(&db, 2, "Пётр").await;
        let a = book(&db, Who::Student(masha.id), tomorrow(10)).await;
        let b = book(&db, Who::Student(petr.id), tomorrow(12)).await;
        let today = config.now().naive_local().date();

        let (_, list) = days(&config, &db, a, false, today, 14)
            .await
            .unwrap()
            .ok()
            .unwrap();
        assert!(!list.is_empty());
        let (_, free_days) = moving::free_days(&config, &db, a, false, today, 14)
            .await
            .unwrap()
            .ok()
            .unwrap();
        let ours: Vec<_> = list.iter().map(|d| (d.day, d.free.clone())).collect();
        assert_eq!(ours, free_days);
        // Список не вырождается в обычную выдачу свободных дней: обмены на дне
        // выбранного урока есть, иначе сравнение выше нечего было бы охранять.
        let day = tomorrow(10).date();
        let slots = list.iter().find(|d| d.day == day).unwrap();
        let swaps: Vec<_> = slots.swaps.iter().map(|(s, o)| (*s, o.id)).collect();
        assert_eq!(
            swaps,
            [
                (tomorrow(12), b),
                (tomorrow(12) + TimeDelta::minutes(30), b)
            ],
            "ожидались обмены с Петром на 12:00 и 12:30"
        );
        let _ = std::fs::remove_file(&path);
    }
}
