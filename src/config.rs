use anyhow::{Context, Result, anyhow, bail};
use chrono::{TimeDelta, prelude::*};
use chrono_tz::Tz;
use std::{env, str::FromStr};

pub struct Config {
    pub id: i64,
    /// Когда присылать репетитору ежедневную сводку; `None` — не присылать.
    pub digest_time: Option<NaiveTime>,
    pub timezone: Tz,
    /// За сколько минут до урока напоминать, по возрастанию, без повторов.
    pub reminders: Vec<u64>,
    pub day_start: NaiveTime,
    pub day_end: NaiveTime,
    pub step_minutes: u64,
    pub lesson_minutes: u64,
    pub database_url: String,
}

impl Config {
    pub fn from_env() -> Result<Config> {
        let day_start = parse_or(
            "WORK_START",
            NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            "временем в формате ЧЧ:ММ",
        )?;
        let day_end = parse_or(
            "WORK_END",
            NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            "временем в формате ЧЧ:ММ",
        )?;
        let step_minutes = parse_or("STEP_MINUTES", 60, "целым неотрицательным числом минут")?;
        let lesson_minutes = parse_or("LESSON_MINUTES", 60, "целым неотрицательным числом минут")?;

        if day_start >= day_end {
            bail!(
                "WORK_START ({}) должен быть раньше WORK_END ({})",
                day_start.format("%H:%M"),
                day_end.format("%H:%M")
            );
        }
        if step_minutes == 0 {
            bail!("STEP_MINUTES должен быть больше нуля");
        }
        if lesson_minutes == 0 {
            bail!("LESSON_MINUTES должен быть больше нуля");
        }

        Ok(Config {
            day_start,
            day_end,
            step_minutes,
            lesson_minutes,
            id: parse_required("ADMIN_ID", "числом")?,
            digest_time: match read_optional("DIGEST_TIME")? {
                Some(value) => Some(parse_value(
                    "DIGEST_TIME",
                    &value,
                    "временем в формате ЧЧ:ММ",
                )?),
                None => None,
            },
            timezone: parse_or(
                "TIMEZONE",
                chrono_tz::Europe::Moscow,
                "названием часового пояса, например Europe/Moscow",
            )?,
            reminders: match read_optional("REMINDER_MINUTES")? {
                Some(value) => parse_minutes_list(&value).with_context(|| {
                    format!(
                        "REMINDER_MINUTES должен быть списком минут больше нуля через запятую, \
                         например 1440,30,5, а получено «{value}»"
                    )
                })?,
                None => vec![5, 30, 24 * 60],
            },
            database_url: read_optional("DATABASE_URL")?
                .unwrap_or_else(|| "sqlite://bot.db".to_string()),
        })
    }

    pub fn is_admin(&self, id: i64) -> bool {
        self.id == id
    }

    /// Текущее время в часовом поясе репетитора, без долей секунды.
    ///
    /// База хранит время текстом и сравнивает строки посимвольно. Доли секунды
    /// дали бы другой формат строки, и такое сравнение начало бы врать.
    pub fn now(&self) -> DateTime<Tz> {
        Utc::now().trunc_subsecs(0).with_timezone(&self.timezone)
    }

    /// Время из базы (UTC) по местному времени репетитора.
    pub fn local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        at.with_timezone(&self.timezone).naive_local()
    }

    /// Длительность урока.
    pub fn lesson(&self) -> TimeDelta {
        // Влезает: минуты из .env, а TimeDelta держит тысячи лет.
        TimeDelta::minutes(self.lesson_minutes as i64)
    }
}

/// «1440, 30,5» → [5, 30, 1440]. None, если список пуст или есть не число либо ноль.
fn parse_minutes_list(value: &str) -> Option<Vec<u64>> {
    let mut list = value
        .split(',')
        .map(|item| item.trim().parse().ok().filter(|&m: &u64| m > 0))
        .collect::<Option<Vec<_>>>()?;
    list.sort_unstable();
    list.dedup();
    Some(list)
}

/// Значение переменной или None, если она не задана или пустая.
fn read_optional(name: &str) -> Result<Option<String>> {
    match env::var(name) {
        Ok(value) if value.trim().is_empty() => Ok(None),
        Ok(value) => Ok(Some(value.trim().to_string())),
        Err(env::VarError::NotPresent) => Ok(None),
        Err(env::VarError::NotUnicode(_)) => Err(anyhow!("{name} содержит не-UTF-8 символы")),
    }
}

fn read_required(name: &str) -> Result<String> {
    read_optional(name)?.with_context(|| format!("переменная окружения {name} не задана"))
}

fn parse_value<T: FromStr>(name: &str, value: &str, expected: &str) -> Result<T> {
    value
        .parse()
        .map_err(|_| anyhow!("{name} должен быть {expected}, а получено «{value}»"))
}

fn parse_required<T: FromStr>(name: &str, expected: &str) -> Result<T> {
    parse_value(name, &read_required(name)?, expected)
}

fn parse_or<T: FromStr>(name: &str, default: T, expected: &str) -> Result<T> {
    match read_optional(name)? {
        Some(value) => parse_value(name, &value, expected),
        None => Ok(default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_minutes_list() {
        assert_eq!(parse_minutes_list("1440,30,5"), Some(vec![5, 30, 1440]));
        assert_eq!(parse_minutes_list(" 30 , 5,30"), Some(vec![5, 30]));
        assert_eq!(parse_minutes_list("30"), Some(vec![30]));
        assert_eq!(parse_minutes_list(""), None);
        assert_eq!(parse_minutes_list("30,,5"), None);
        assert_eq!(parse_minutes_list("30,0"), None);
        assert_eq!(parse_minutes_list("полчаса"), None);
    }
}
