use chrono::{Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta};
use std::collections::HashSet;
use std::iter;

/// Полуинтервал [start, end): урок 10:00–11:00 не мешает уроку с 11:00.
/// Внутри дня это `NaiveTime`, для серий по неделям — `NaiveDateTime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval<T = NaiveTime> {
    pub start: T,
    pub end: T,
}

impl<T: Ord> Interval<T> {
    pub fn new(start: T, end: T) -> Interval<T> {
        Interval { start, end }
    }

    pub fn overlaps(&self, other: &Interval<T>) -> bool {
        self.start < other.end && other.start < self.end
    }
}

/// Начала слотов рабочего дня: с `day_start` с шагом `step_minutes`.
/// Слот длится `step_minutes` и должен закончиться не позже `day_end`.
pub fn day_slots(day_start: NaiveTime, day_end: NaiveTime, step_minutes: u64) -> Vec<NaiveTime> {
    let Some(step) = minutes(step_minutes) else {
        return Vec::new();
    };

    let mut slots = Vec::new();
    let mut start = day_start;
    loop {
        // NaiveTime при переходе через полночь заворачивается, такой слот не влезает.
        let (end, wrapped) = start.overflowing_add_signed(step);
        if wrapped != 0 || end > day_end {
            break;
        }
        slots.push(start);
        start = end;
    }
    slots
}

/// Кандидаты в начала уроков длиной `lesson_minutes`, разделённые на свободные и занятые.
/// Кандидаты идут с шагом `step_minutes` от `day_start`; урок должен закончиться до `day_end`
/// и не начинаться раньше `now` (None — день не сегодня). Свободная половина — начала
/// кандидатов, не пересекающихся с `busy`; занятая — интервалы остальных кандидатов,
/// каждый один раз, даже если кандидат пересекается с несколькими `busy`.
/// Обе половины вместе — полный список кандидатов: свободный и занятый списки не могут разойтись.
pub fn slots_split(
    day_start: NaiveTime,
    day_end: NaiveTime,
    step_minutes: u64,
    lesson_minutes: u64,
    busy: &[Interval],
    now: Option<NaiveTime>,
) -> (Vec<NaiveTime>, Vec<Interval>) {
    let (Some(step), Some(lesson)) = (minutes(step_minutes), minutes(lesson_minutes)) else {
        return (Vec::new(), Vec::new());
    };

    let (taken, free): (Vec<_>, Vec<_>) =
        // Кандидаты с шагом от начала дня, пока не перевалили за полночь.
        iter::successors(Some(day_start), |&start| {
            let (next, wrapped) = start.overflowing_add_signed(step);
            (wrapped == 0).then_some(next)
        })
        // Первый не поместившийся урок обрывает перебор: дальше кандидаты только позже.
        .map_while(|start| {
            let (end, wrapped) = start.overflowing_add_signed(lesson);
            (wrapped == 0 && end <= day_end).then(|| Interval::new(start, end))
        })
        .filter(|lesson| now.is_none_or(|now| lesson.start >= now))
        .partition(|lesson| busy.iter().any(|b| lesson.overlaps(b)));

    (free.into_iter().map(|l| l.start).collect(), taken)
}

/// Начала уроков длиной `lesson_minutes`, которые можно предложить на день, —
/// свободная половина `slots_split`.
pub fn free_slots(
    day_start: NaiveTime,
    day_end: NaiveTime,
    step_minutes: u64,
    lesson_minutes: u64,
    busy: &[Interval],
    now: Option<NaiveTime>,
) -> Vec<NaiveTime> {
    slots_split(day_start, day_end, step_minutes, lesson_minutes, busy, now).0
}

/// Части занятых интервалов, попавшие в день `day` до `day_end`, в виде времени дня
/// для `free_slots`. Урок, начатый накануне и идущий за полночь, занимает день с 00:00.
pub fn busy_on(
    day: NaiveDate,
    day_end: NaiveTime,
    busy: &[Interval<NaiveDateTime>],
) -> Vec<Interval> {
    let (from, to) = (day.and_time(NaiveTime::MIN), day.and_time(day_end));
    busy.iter()
        .filter_map(|b| {
            let (start, end) = (b.start.max(from), b.end.min(to));
            (start < end).then(|| Interval::new(start.time(), end.time()))
        })
        .collect()
}

/// Самая длинная серия — полгода. Опечатка вроде 500 недель не должна создать 500 уроков.
pub const MAX_SERIES_WEEKS: u32 = 26;

/// Серия длиннее `MAX_SERIES_WEEKS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooManyWeeks {
    pub max: u32,
}

/// Начала уроков еженедельной серии: `first`, через неделю, ... — всего `weeks` штук.
///
/// Время — локальное время репетитора без пояса. Неделя прибавляется к «17:00 вторника»
/// и даёт «17:00 следующего вторника» даже через перевод часов. В UTC урок бы съехал
/// на час, поэтому в UTC переводим только при записи в базу, каждый урок отдельно.
///
/// Предел проверяется здесь, а не у вызывающего: так его нельзя забыть, а `TooManyWeeks`
/// несёт `max`, чтобы бот мог сказать репетитору, сколько можно.
pub fn weekly_series(
    first: NaiveDateTime,
    weeks: u32,
) -> Result<impl Iterator<Item = NaiveDateTime>, TooManyWeeks> {
    if weeks > MAX_SERIES_WEEKS {
        return Err(TooManyWeeks {
            max: MAX_SERIES_WEEKS,
        });
    }
    // move: итератор живёт дольше функции, поэтому забирает `first` себе.
    Ok((0..weeks).map(move |week| first + TimeDelta::weeks(i64::from(week))))
}

/// Серия, разложенная на свободные и занятые даты. Обе группы нужны, чтобы предложить
/// «6 из 8 свободны, 15.11 и 22.11 заняты» вместо отказа во всей серии.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeriesCheck {
    pub free: Vec<NaiveDateTime>,
    pub taken: Vec<NaiveDateTime>,
}

/// Делит начала уроков длиной `lesson` на те, что не пересекаются с `busy`, и остальные.
/// Порядок внутри групп сохраняется.
pub fn check_series(
    starts: impl IntoIterator<Item = NaiveDateTime>,
    lesson: TimeDelta,
    busy: &[Interval<NaiveDateTime>],
) -> SeriesCheck {
    let (taken, free): (Vec<_>, Vec<_>) = starts.into_iter().partition(|&start| {
        let lesson = Interval::new(start, start + lesson);
        busy.iter().any(|b| lesson.overlaps(b))
    });
    SeriesCheck { free, taken }
}

/// Сдвигает каждый урок серии на `by`: на день вперёд, на час назад и т. п.
pub fn shift_series(
    starts: impl IntoIterator<Item = NaiveDateTime>,
    by: TimeDelta,
) -> impl Iterator<Item = NaiveDateTime> {
    starts.into_iter().map(move |start| start + by)
}

/// Урок, который переносится: где он сейчас и где окажется.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move {
    pub lesson_id: i64,
    pub from: Interval<NaiveDateTime>,
    pub to: Interval<NaiveDateTime>,
}

/// Сдвигает уроки на `by`, сохраняя длительность каждого. Разница одна на всех,
/// поэтому у серии сохраняется ритм: был каждый вторник в 17:00, стал каждую среду в 18:00.
pub fn shift_lessons(lessons: &[(i64, Interval<NaiveDateTime>)], by: TimeDelta) -> Vec<Move> {
    let starts = shift_series(lessons.iter().map(|(_, from)| from.start), by);
    lessons
        .iter()
        .zip(starts)
        .map(|(&(lesson_id, from), start)| Move {
            lesson_id,
            from,
            to: Interval::new(start, start + (from.end - from.start)),
        })
        .collect()
}

/// Переносы, разделённые на те, что встают на свободное время, и остальные.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveCheck {
    pub free: Vec<Move>,
    pub taken: Vec<Move>,
}

/// Делит переносы на свободные и занятые. `busy` — занятые уроки вместе с id,
/// в том числе сами переносимые на старых местах.
///
/// Переносимый урок со своего старого места уходит, поэтому старое место ему
/// не мешает: урок 16:00–17:00 можно сдвинуть на 16:30. Это касается всех переносимых
/// уроков, а не только выбранного: при сдвиге серии на неделю урок встаёт на старое
/// место следующего, который тоже уезжает.
///
/// Но урок с занятым новым временем остаётся на старом месте, и это место снова
/// занято. Оно может помешать другому уроку серии, поэтому проверка повторяется,
/// пока занятых не перестанет прибавляться. Занятых только больше, так что цикл конечен.
pub fn check_moves(moves: &[Move], busy: &[(i64, Interval<NaiveDateTime>)]) -> MoveCheck {
    let mut moving: HashSet<i64> = moves.iter().map(|m| m.lesson_id).collect();
    loop {
        let mut others = busy.to_vec();
        others.retain(|(id, _)| !moving.contains(id));
        let (taken, free): (Vec<Move>, Vec<Move>) = moves
            .iter()
            .partition(|m| others.iter().any(|(_, b)| m.to.overlaps(b)));
        let before = moving.len();
        for m in &taken {
            moving.remove(&m.lesson_id);
        }
        // Новых занятых нет: картина устоялась.
        if moving.len() == before {
            return MoveCheck { free, taken };
        }
    }
}

/// Понедельник недели, в которую попадает `day`.
pub fn week_start(day: NaiveDate) -> NaiveDate {
    day - TimeDelta::days(day.weekday().num_days_from_monday() as i64)
}

/// Длительность в минутах или None, если она нулевая или не помещается в TimeDelta.
fn minutes(minutes: u64) -> Option<TimeDelta> {
    TimeDelta::try_minutes(i64::try_from(minutes).ok()?).filter(|d| *d > TimeDelta::zero())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc, Weekday};

    /// Время из строки "ЧЧ:ММ".
    fn t(s: &str) -> NaiveTime {
        NaiveTime::parse_from_str(s, "%H:%M")
            .unwrap_or_else(|_| panic!("плохое время в тесте: {s}"))
    }

    /// Список времён из строк "ЧЧ:ММ".
    fn ts(items: &[&str]) -> Vec<NaiveTime> {
        items.iter().map(|s| t(s)).collect()
    }

    /// Интервал "ЧЧ:ММ"–"ЧЧ:ММ".
    fn span(start: &str, end: &str) -> Interval {
        Interval::new(t(start), t(end))
    }

    #[test]
    fn slots_cover_working_day() {
        assert_eq!(
            day_slots(t("09:00"), t("12:00"), 60),
            ts(&["09:00", "10:00", "11:00"])
        );
        assert_eq!(
            day_slots(t("10:00"), t("11:30"), 30),
            ts(&["10:00", "10:30", "11:00"])
        );
    }

    #[test]
    fn last_slot_must_fit_before_day_end() {
        assert_eq!(
            day_slots(t("09:00"), t("11:30"), 60),
            ts(&["09:00", "10:00"])
        );
        assert!(day_slots(t("09:00"), t("09:45"), 60).is_empty());
    }

    #[test]
    fn slots_do_not_wrap_past_midnight() {
        assert_eq!(day_slots(t("22:00"), t("23:59"), 60), ts(&["22:00"]));
    }

    #[test]
    fn zero_step_gives_no_slots() {
        assert!(day_slots(t("09:00"), t("21:00"), 0).is_empty());
    }

    #[test]
    fn busy_intervals_remove_overlapping_slots() {
        let busy = [span("10:00", "11:00"), span("12:30", "13:15")];
        assert_eq!(
            free_slots(t("09:00"), t("15:00"), 60, 60, &busy, None),
            ts(&["09:00", "11:00", "14:00"])
        );
    }

    #[test]
    fn touching_intervals_do_not_overlap() {
        let busy = [span("09:00", "10:00")];
        assert_eq!(
            free_slots(t("09:00"), t("11:00"), 60, 60, &busy, None),
            ts(&["10:00"])
        );
        assert_eq!(
            free_slots(t("09:00"), t("11:00"), 60, 60, &[], None),
            ts(&["09:00", "10:00"])
        );
    }

    /// overlaps для пары в обоих порядках: результат не должен зависеть от порядка.
    fn overlap(a: Interval, b: Interval) -> bool {
        let result = a.overlaps(&b);
        assert_eq!(
            result,
            b.overlaps(&a),
            "overlaps несимметрична для {a:?} и {b:?}"
        );
        result
    }

    #[test]
    fn partial_overlap() {
        assert!(overlap(span("10:00", "11:00"), span("10:30", "11:30")));
        // Перекрытие в одну минуту тоже считается.
        assert!(overlap(span("10:00", "11:00"), span("10:59", "12:00")));
    }

    #[test]
    fn one_inside_another() {
        assert!(overlap(span("10:00", "12:00"), span("10:30", "11:00")));
        // Общее начало или общий конец.
        assert!(overlap(span("10:00", "12:00"), span("10:00", "11:00")));
        assert!(overlap(span("10:00", "12:00"), span("11:00", "12:00")));
        // Совпадающие интервалы.
        assert!(overlap(span("10:00", "11:00"), span("10:00", "11:00")));
    }

    #[test]
    fn touching_do_not_overlap() {
        assert!(!overlap(span("10:00", "11:00"), span("11:00", "12:00")));
    }

    #[test]
    fn far_apart_do_not_overlap() {
        assert!(!overlap(span("09:00", "10:00"), span("14:00", "15:00")));
    }

    #[test]
    fn empty_day_offers_all_slots() {
        assert_eq!(
            free_slots(t("09:00"), t("12:00"), 60, 60, &[], None),
            ts(&["09:00", "10:00", "11:00"])
        );
    }

    #[test]
    fn busy_lesson_blocks_slots_running_into_it() {
        // Урок с 10:30 закончился бы в 11:30 и залез бы на занятое 11:00–12:00.
        let busy = [span("11:00", "12:00")];
        assert_eq!(
            free_slots(t("09:00"), t("13:00"), 30, 60, &busy, None),
            ts(&["09:00", "09:30", "10:00", "12:00"])
        );
    }

    #[test]
    fn past_time_is_hidden() {
        assert_eq!(
            free_slots(t("09:00"), t("13:00"), 60, 60, &[], Some(t("10:15"))),
            ts(&["11:00", "12:00"])
        );
        // Слот, начинающийся ровно сейчас, ещё предлагается.
        assert_eq!(
            free_slots(t("09:00"), t("13:00"), 60, 60, &[], Some(t("11:00"))),
            ts(&["11:00", "12:00"])
        );
    }

    #[test]
    fn lesson_not_fitting_before_day_end_is_not_offered() {
        // С 11:00 урок закончился бы в 12:00, позже конца дня.
        assert_eq!(
            free_slots(t("09:00"), t("11:30"), 30, 60, &[], None),
            ts(&["09:00", "09:30", "10:00", "10:30"])
        );
    }

    #[test]
    fn lesson_length_not_multiple_of_step() {
        // Шаг 30, урок 45: с 10:30 урок кончился бы в 11:15.
        assert_eq!(
            free_slots(t("09:00"), t("11:00"), 30, 45, &[], None),
            ts(&["09:00", "09:30", "10:00"])
        );
        // 10:00–10:45 задевает занятое 10:30–11:00, а 11:00–11:45 уже нет.
        let busy = [span("10:30", "11:00")];
        assert_eq!(
            free_slots(t("09:00"), t("12:00"), 30, 45, &busy, None),
            ts(&["09:00", "09:30", "11:00"])
        );
    }

    #[test]
    fn rescheduled_lesson_does_not_block_itself() {
        let moved = span("16:00", "17:00");
        let busy = vec![moved, span("18:00", "19:00")];

        // Если переносимый урок остался в занятых, он мешает сам себе.
        assert_eq!(
            free_slots(t("15:00"), t("19:00"), 30, 60, &busy, None),
            ts(&["15:00", "17:00"])
        );

        // Вызывающий убирает его из списка, и 16:00–17:00 → 16:30 разрешён.
        let others: Vec<_> = busy.into_iter().filter(|b| *b != moved).collect();
        let free = free_slots(t("15:00"), t("19:00"), 30, 60, &others, None);
        assert!(free.contains(&t("16:30")));
        assert_eq!(free, ts(&["15:00", "15:30", "16:00", "16:30", "17:00"]));
    }

    #[test]
    fn slots_split_free_half_matches_free_slots() {
        let busy = [span("10:00", "11:00"), span("12:30", "13:15")];
        let (free, taken) = slots_split(t("09:00"), t("15:00"), 60, 60, &busy, None);
        assert_eq!(free, ts(&["09:00", "11:00", "14:00"]));
        // Делегирование: свободная половина — ровно то, что возвращает free_slots.
        assert_eq!(
            free,
            free_slots(t("09:00"), t("15:00"), 60, 60, &busy, None)
        );
        // 13:00–14:00 задевает занятое 12:30–13:15, а 14:00–15:00 влезает ровно к концу дня.
        assert_eq!(
            taken,
            vec![
                span("10:00", "11:00"),
                span("12:00", "13:00"),
                span("13:00", "14:00")
            ]
        );
    }

    #[test]
    fn taken_candidate_appears_once_over_two_busy() {
        // Кандидат 10:00–11:00 пересекается с обоими занятыми интервалами, но попадает
        // в занятую половину ровно один раз.
        let busy = [span("10:00", "10:30"), span("10:45", "11:00")];
        let (free, taken) = slots_split(t("09:00"), t("12:00"), 60, 60, &busy, None);
        assert_eq!(free, ts(&["09:00", "11:00"]));
        assert_eq!(taken, vec![span("10:00", "11:00")]);
    }

    #[test]
    fn slots_split_halves_partition_all_candidates() {
        // Обе половины вместе — полный список кандидатов, обе по хронологии.
        let busy = [span("10:00", "10:30")];
        let (free, taken) = slots_split(t("09:00"), t("12:00"), 30, 60, &busy, None);
        // 10:30–11:30 только касается занятого 10:00–10:30 — не пересекается.
        assert_eq!(free, ts(&["09:00", "10:30", "11:00"]));
        assert_eq!(taken, vec![span("09:30", "10:30"), span("10:00", "11:00")]);
    }

    #[test]
    fn slots_split_hides_past_candidates_in_both_halves() {
        let busy = [span("11:00", "12:00")];
        // Кандидаты 09:00 и 10:00 убраны из обеих половин.
        let (free, taken) = slots_split(t("09:00"), t("13:00"), 60, 60, &busy, Some(t("10:15")));
        assert_eq!(free, ts(&["12:00"]));
        assert_eq!(taken, vec![span("11:00", "12:00")]);

        // Кандидат, начинающийся ровно сейчас, остаётся и в занятой половине.
        let (free, taken) = slots_split(t("09:00"), t("13:00"), 60, 60, &busy, Some(t("11:00")));
        assert_eq!(free, ts(&["12:00"]));
        assert_eq!(taken, vec![span("11:00", "12:00")]);
    }

    #[test]
    fn slots_split_clamps_taken_half_to_day_end() {
        // Кандидат 11:00–12:00 пересёкся бы с занятым, но не влезает до конца дня.
        let busy = [span("11:00", "12:00")];
        let (free, taken) = slots_split(t("09:00"), t("11:30"), 60, 60, &busy, None);
        assert_eq!(free, ts(&["09:00", "10:00"]));
        assert!(taken.is_empty());
    }

    #[test]
    fn slots_split_zero_step_gives_empty_halves() {
        assert_eq!(
            slots_split(t("09:00"), t("21:00"), 0, 60, &[], None),
            (Vec::new(), Vec::new())
        );
        assert_eq!(
            slots_split(t("09:00"), t("21:00"), 60, 0, &[], None),
            (Vec::new(), Vec::new())
        );
    }

    /// Дата и время из строки "ГГГГ-ММ-ДД ЧЧ:ММ".
    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M")
            .unwrap_or_else(|_| panic!("плохая дата в тесте: {s}"))
    }

    /// Список дат из строк "ГГГГ-ММ-ДД ЧЧ:ММ".
    fn dts(items: &[&str]) -> Vec<NaiveDateTime> {
        items.iter().map(|s| dt(s)).collect()
    }

    /// Занятый интервал между датами "ГГГГ-ММ-ДД ЧЧ:ММ".
    fn busy(start: &str, end: &str) -> Interval<NaiveDateTime> {
        Interval::new(dt(start), dt(end))
    }

    /// Серия, собранная в вектор; предел в этих тестах не превышается.
    fn series(first: &str, weeks: u32) -> Vec<NaiveDateTime> {
        weekly_series(dt(first), weeks).unwrap().collect()
    }

    #[test]
    fn four_weeks_give_four_lessons_same_weekday_and_time() {
        let lessons = series("2026-11-03 17:00", 4);
        assert_eq!(lessons.len(), 4);
        assert!(lessons.iter().all(|l| l.weekday() == Weekday::Tue));
        assert!(lessons.iter().all(|l| l.time() == t("17:00")));
        assert_eq!(
            lessons,
            dts(&[
                "2026-11-03 17:00",
                "2026-11-10 17:00",
                "2026-11-17 17:00",
                "2026-11-24 17:00",
            ])
        );
    }

    #[test]
    fn series_crosses_month_and_year_end() {
        assert_eq!(
            series("2026-12-15 17:00", 4),
            dts(&[
                "2026-12-15 17:00",
                "2026-12-22 17:00",
                "2026-12-29 17:00",
                "2027-01-05 17:00",
            ])
        );
    }

    #[test]
    fn zero_weeks_give_no_lessons() {
        assert!(series("2026-11-03 17:00", 0).is_empty());
    }

    #[test]
    fn series_longer_than_half_year_is_rejected() {
        assert_eq!(series("2026-11-03 17:00", MAX_SERIES_WEEKS).len(), 26);
        assert_eq!(
            weekly_series(dt("2026-11-03 17:00"), MAX_SERIES_WEEKS + 1).err(),
            Some(TooManyWeeks {
                max: MAX_SERIES_WEEKS
            })
        );
        assert!(weekly_series(dt("2026-11-03 17:00"), 500).is_err());
    }

    #[test]
    fn series_keeps_local_time_across_dst_change() {
        // В Берлине 25.10.2026 (последнее воскресенье октября) часы переводятся с UTC+2 на UTC+1.
        let lessons = series("2026-10-20 17:00", 3);
        // По местному времени урок остаётся в 17:00 по обе стороны перевода.
        assert_eq!(
            lessons,
            dts(&["2026-10-20 17:00", "2026-10-27 17:00", "2026-11-03 17:00"])
        );

        // А в UTC эти же уроки на час расходятся: прибавляй мы неделю к UTC,
        // после перевода урок съехал бы на 18:00 по местному.
        let berlin = chrono_tz::Europe::Berlin;
        let utc: Vec<_> = lessons
            .iter()
            .map(|l| berlin.from_local_datetime(l).unwrap().with_timezone(&Utc))
            .collect();
        assert_eq!(
            utc,
            vec![
                Utc.with_ymd_and_hms(2026, 10, 20, 15, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 10, 27, 16, 0, 0).unwrap(),
                Utc.with_ymd_and_hms(2026, 11, 3, 16, 0, 0).unwrap(),
            ]
        );
    }

    #[test]
    fn series_without_conflicts_is_all_free() {
        let lessons = series("2026-11-03 17:00", 4);
        let busy = [busy("2026-11-04 17:00", "2026-11-04 18:00")];
        let check = check_series(lessons.clone(), TimeDelta::hours(1), &busy);
        assert_eq!(check.free, lessons);
        assert!(check.taken.is_empty());
    }

    #[test]
    fn conflict_in_the_middle_of_series() {
        let busy = [busy("2026-11-17 16:30", "2026-11-17 17:30")];
        let check = check_series(series("2026-11-03 17:00", 4), TimeDelta::hours(1), &busy);
        assert_eq!(
            check.free,
            dts(&["2026-11-03 17:00", "2026-11-10 17:00", "2026-11-24 17:00"])
        );
        assert_eq!(check.taken, dts(&["2026-11-17 17:00"]));
    }

    #[test]
    fn lesson_touching_busy_one_is_not_a_conflict() {
        // Занято 16:00–17:00 и 18:00–19:00, урок 17:00–18:00 стоит вплотную к обоим.
        let busy = [
            busy("2026-11-10 16:00", "2026-11-10 17:00"),
            busy("2026-11-10 18:00", "2026-11-10 19:00"),
        ];
        let check = check_series(series("2026-11-03 17:00", 2), TimeDelta::hours(1), &busy);
        assert_eq!(check.free.len(), 2);
        assert!(check.taken.is_empty());
    }

    #[test]
    fn busy_on_clips_to_the_day() {
        let day = NaiveDate::from_ymd_opt(2026, 11, 3).unwrap();
        let all = [
            // Накануне: в день не попадает.
            busy("2026-11-02 17:00", "2026-11-02 18:00"),
            // С вечера накануне до утра: занимает день с полуночи.
            busy("2026-11-02 23:00", "2026-11-03 01:00"),
            busy("2026-11-03 10:00", "2026-11-03 11:00"),
            // Заходит за конец рабочего дня: обрезается по нему.
            busy("2026-11-03 20:30", "2026-11-03 22:00"),
            // Целиком после конца рабочего дня и на следующий день.
            busy("2026-11-03 21:00", "2026-11-03 22:00"),
            busy("2026-11-04 10:00", "2026-11-04 11:00"),
        ];
        assert_eq!(
            busy_on(day, t("21:00"), &all),
            vec![
                span("00:00", "01:00"),
                span("10:00", "11:00"),
                span("20:30", "21:00")
            ]
        );
    }

    #[test]
    fn shift_one_day_forward() {
        let shifted: Vec<_> =
            shift_series(series("2026-11-03 17:00", 2), TimeDelta::days(1)).collect();
        assert_eq!(shifted, dts(&["2026-11-04 17:00", "2026-11-11 17:00"]));
    }

    #[test]
    fn shift_one_hour_back() {
        let shifted: Vec<_> =
            shift_series(series("2026-11-03 17:00", 2), TimeDelta::hours(-1)).collect();
        assert_eq!(shifted, dts(&["2026-11-03 16:00", "2026-11-10 16:00"]));
    }

    #[test]
    fn shift_from_tuesday_to_monday() {
        let shifted: Vec<_> =
            shift_series(series("2026-12-29 17:00", 2), TimeDelta::days(-1)).collect();
        assert!(shifted.iter().all(|l| l.weekday() == Weekday::Mon));
        assert_eq!(shifted, dts(&["2026-12-28 17:00", "2027-01-04 17:00"]));
    }

    /// Уроки серии с id 1, 2, ... длиной в час.
    fn numbered(starts: &[NaiveDateTime]) -> Vec<(i64, Interval<NaiveDateTime>)> {
        (1..)
            .zip(starts)
            .map(|(id, &start)| (id, Interval::new(start, start + TimeDelta::hours(1))))
            .collect()
    }

    fn moved_ids(moves: &[Move]) -> Vec<i64> {
        moves.iter().map(|m| m.lesson_id).collect()
    }

    #[test]
    fn shift_keeps_rhythm_and_length() {
        let lessons = vec![
            (1, busy("2026-11-03 17:00", "2026-11-03 18:00")),
            (2, busy("2026-11-10 17:00", "2026-11-10 17:45")),
        ];
        let moves = shift_lessons(&lessons, TimeDelta::hours(25));
        assert_eq!(
            moves.iter().map(|m| m.to).collect::<Vec<_>>(),
            [
                busy("2026-11-04 18:00", "2026-11-04 19:00"),
                busy("2026-11-11 18:00", "2026-11-11 18:45"),
            ]
        );
        assert_eq!(moves[1].from, lessons[1].1);
    }

    #[test]
    fn lesson_moved_half_an_hour_does_not_block_itself() {
        let lessons = numbered(&dts(&["2026-11-03 16:00"]));
        let moves = shift_lessons(&lessons, TimeDelta::minutes(30));
        let check = check_moves(&moves, &lessons);
        assert_eq!(check.free, moves);
        assert!(check.taken.is_empty());
    }

    #[test]
    fn series_moved_later_same_day() {
        // Вторники 17:00 → вторники 17:30: каждый урок задевает своё старое место,
        // и это не конфликт.
        let lessons = numbered(&series("2026-11-03 17:00", 4));
        let moves = shift_lessons(&lessons, TimeDelta::minutes(30));
        let check = check_moves(&moves, &lessons);
        assert_eq!(moved_ids(&check.free), [1, 2, 3, 4]);
        // Чужой урок мешает только своему вторнику.
        let mut busy_too = lessons.clone();
        busy_too.push((9, busy("2026-11-17 18:00", "2026-11-17 19:00")));
        let check = check_moves(&moves, &busy_too);
        assert_eq!(moved_ids(&check.free), [1, 2, 4]);
        assert_eq!(moved_ids(&check.taken), [3]);
    }

    #[test]
    fn series_moved_a_week_lands_on_its_own_old_places() {
        // Урок 3.11 встаёт на место урока 10.11, который тоже уезжает.
        let lessons = numbered(&series("2026-11-03 17:00", 3));
        let moves = shift_lessons(&lessons, TimeDelta::weeks(1));
        let check = check_moves(&moves, &lessons);
        assert_eq!(moved_ids(&check.free), [1, 2, 3]);
    }

    #[test]
    fn lesson_left_in_place_blocks_the_previous_one() {
        // Сдвиг на неделю, а 24.11 занято чужим уроком: третий урок остаётся на 17.11,
        // второму туда уже нельзя, и так по цепочке до первого.
        let lessons = numbered(&series("2026-11-03 17:00", 3));
        let moves = shift_lessons(&lessons, TimeDelta::weeks(1));
        let mut all = lessons.clone();
        all.push((9, busy("2026-11-24 17:00", "2026-11-24 18:00")));
        let check = check_moves(&moves, &all);
        assert!(check.free.is_empty());
        assert_eq!(moved_ids(&check.taken), [1, 2, 3]);
    }

    #[test]
    fn week_starts_on_monday() {
        let day = |s| NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap();
        // Понедельник остаётся собой, воскресенье относится к прошедшему понедельнику.
        assert_eq!(week_start(day("2026-11-02")), day("2026-11-02"));
        assert_eq!(week_start(day("2026-11-05")), day("2026-11-02"));
        assert_eq!(week_start(day("2026-11-08")), day("2026-11-02"));
        // Неделя через границу года.
        assert_eq!(week_start(day("2027-01-01")), day("2026-12-28"));
    }
}
