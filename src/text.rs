//! Даты и время уроков по-русски: для кнопок, экранов и уведомлений.

use chrono::{Datelike, NaiveDate, NaiveDateTime, Weekday};

/// «пн», «вт», ... для кнопок с датами.
pub fn weekday_short(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "пн",
        Weekday::Tue => "вт",
        Weekday::Wed => "ср",
        Weekday::Thu => "чт",
        Weekday::Fri => "пт",
        Weekday::Sat => "сб",
        Weekday::Sun => "вс",
    }
}

pub fn weekday_name(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "понедельник",
        Weekday::Tue => "вторник",
        Weekday::Wed => "среда",
        Weekday::Thu => "четверг",
        Weekday::Fri => "пятница",
        Weekday::Sat => "суббота",
        Weekday::Sun => "воскресенье",
    }
}

/// «каждый вторник», «каждую среду», «каждое воскресенье»: род у дней разный.
pub fn every_weekday(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "каждый понедельник",
        Weekday::Tue => "каждый вторник",
        Weekday::Wed => "каждую среду",
        Weekday::Thu => "каждый четверг",
        Weekday::Fri => "каждую пятницу",
        Weekday::Sat => "каждую субботу",
        Weekday::Sun => "каждое воскресенье",
    }
}

/// «со вторника», «со среды»: откуда переносятся занятия.
pub fn from_weekday(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "с понедельника",
        Weekday::Tue => "со вторника",
        Weekday::Wed => "со среды",
        Weekday::Thu => "с четверга",
        Weekday::Fri => "с пятницы",
        Weekday::Sat => "с субботы",
        Weekday::Sun => "с воскресенья",
    }
}

/// «на вторник», «на среду»: куда переносятся занятия.
pub fn to_weekday(day: Weekday) -> &'static str {
    match day {
        Weekday::Mon => "на понедельник",
        Weekday::Tue => "на вторник",
        Weekday::Wed => "на среду",
        Weekday::Thu => "на четверг",
        Weekday::Fri => "на пятницу",
        Weekday::Sat => "на субботу",
        Weekday::Sun => "на воскресенье",
    }
}

/// «3.11», «2.01».
pub fn date(day: NaiveDate) -> String {
    day.format("%-d.%m").to_string()
}

/// «вт 3.11» для кнопки.
pub fn day_button(day: NaiveDate) -> String {
    format!("{} {}", weekday_short(day.weekday()), date(day))
}

/// «17:00».
pub fn time(at: NaiveDateTime) -> String {
    at.format("%H:%M").to_string()
}

/// «вт 3.11 17:00».
pub fn short_moment(at: NaiveDateTime) -> String {
    format!("{} {}", day_button(at.date()), time(at))
}

/// «вторник, 3.11 в 17:00».
pub fn moment(at: NaiveDateTime) -> String {
    format!(
        "{}, {} в {}",
        weekday_name(at.weekday()),
        date(at.date()),
        time(at)
    )
}

/// «3.11, 10.11».
pub fn dates(items: &[NaiveDateTime]) -> String {
    items
        .iter()
        .map(|at| date(at.date()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Число со словом в нужной форме: `count(8, ["урок", "урока", "уроков"])` — «8 уроков».
pub fn count(n: usize, forms: [&str; 3]) -> String {
    let form = match (n % 10, n % 100) {
        (_, 11..=14) => forms[2],
        (1, _) => forms[0],
        (2..=4, _) => forms[1],
        _ => forms[2],
    };
    format!("{n} {form}")
}

/// Уроки одной строкой: разовый — «вторник, 3.11 в 17:00», серия —
/// «каждый вторник в 17:00, 8 уроков, с 3.11 по 22.12». `skipped` — даты серии,
/// пропущенные из-за занятого времени. Все уроки серии в один день недели и в одно время.
pub fn lessons_summary(starts: &[NaiveDateTime], skipped: &[NaiveDateTime]) -> String {
    let (Some(first), Some(last)) = (starts.first(), starts.last()) else {
        return String::new();
    };
    if starts.len() == 1 && skipped.is_empty() {
        return moment(*first);
    }
    let mut text = format!(
        "{} в {}, {}, с {} по {}",
        every_weekday(first.weekday()),
        time(*first),
        count(starts.len(), ["урок", "урока", "уроков"]),
        date(first.date()),
        date(last.date())
    );
    if !skipped.is_empty() {
        text.push_str(&format!(", кроме {}", dates(skipped)));
    }
    text
}

/// Перенос одного урока: «вт 14.11 17:00 → ср 15.11 18:00».
pub fn lesson_move(from: NaiveDateTime, to: NaiveDateTime) -> String {
    format!("{} → {}", short_moment(from), short_moment(to))
}

/// Перенос серии по первому уроку: «со вторника 17:00 на среду 18:00, начиная с 15.11».
/// `skipped` — уроки, оставшиеся на старом времени (старые начала).
pub fn series_move(from: NaiveDateTime, to: NaiveDateTime, skipped: &[NaiveDateTime]) -> String {
    let mut text = format!(
        "{} {} {} {}, начиная с {}",
        from_weekday(from.weekday()),
        time(from),
        to_weekday(to.weekday()),
        time(to),
        date(to.date())
    );
    if !skipped.is_empty() {
        text.push_str(&format!(", кроме {}", dates(skipped)));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::weekly_series;

    fn dt(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn plural_forms() {
        let forms = ["урок", "урока", "уроков"];
        assert_eq!(count(1, forms), "1 урок");
        assert_eq!(count(4, forms), "4 урока");
        assert_eq!(count(8, forms), "8 уроков");
        assert_eq!(count(11, forms), "11 уроков");
        assert_eq!(count(21, forms), "21 урок");
        assert_eq!(count(22, forms), "22 урока");
    }

    #[test]
    fn one_lesson_is_a_date() {
        assert_eq!(
            lessons_summary(&[dt("2026-11-03 17:00")], &[]),
            "вторник, 3.11 в 17:00"
        );
    }

    #[test]
    fn series_is_one_human_line() {
        let starts: Vec<_> = weekly_series(dt("2026-11-14 17:00"), 8).unwrap().collect();
        assert_eq!(
            lessons_summary(&starts, &[]),
            "каждую субботу в 17:00, 8 уроков, с 14.11 по 2.01"
        );
    }

    #[test]
    fn series_with_skipped_dates() {
        let mut starts: Vec<_> = weekly_series(dt("2026-11-03 17:00"), 4).unwrap().collect();
        let skipped = vec![starts.remove(1), starts.remove(1)];
        assert_eq!(
            lessons_summary(&starts, &skipped),
            "каждый вторник в 17:00, 2 урока, с 3.11 по 24.11, кроме 10.11, 17.11"
        );
    }

    #[test]
    fn move_texts() {
        assert_eq!(
            lesson_move(dt("2026-11-17 17:00"), dt("2026-11-18 18:00")),
            "вт 17.11 17:00 → ср 18.11 18:00"
        );
        assert_eq!(
            series_move(dt("2026-11-17 17:00"), dt("2026-11-18 18:00"), &[]),
            "со вторника 17:00 на среду 18:00, начиная с 18.11"
        );
        assert_eq!(
            series_move(
                dt("2026-11-17 17:00"),
                dt("2026-11-18 18:00"),
                &[dt("2026-11-24 17:00")]
            ),
            "со вторника 17:00 на среду 18:00, начиная с 18.11, кроме 24.11"
        );
    }
}
