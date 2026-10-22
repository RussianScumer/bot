use anyhow::{Context, Result, anyhow, bail};
use chrono::prelude::*;
use chrono_tz::Tz;
use std::{env, str::FromStr};

pub struct Config {
    pub id: i64,
    pub time: NaiveTime,
    pub timezone: Tz,
    pub minutes: u64,
    pub day_start: NaiveTime,
    pub day_end: NaiveTime,
    pub step_minutes: u64,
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

        Ok(Config {
            day_start,
            day_end,
            step_minutes,
            id: parse_required("ADMIN_ID", "числом")?,
            time: parse_or(
                "REMINDER_TIME",
                NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
                "временем в формате ЧЧ:ММ",
            )?,
            timezone: parse_or(
                "TIMEZONE",
                chrono_tz::Europe::Moscow,
                "названием часового пояса, например Europe/Moscow",
            )?,
            minutes: parse_or("REMINDER_MINUTES", 30, "целым неотрицательным числом минут")?,
            database_url: read_optional("DATABASE_URL")?
                .unwrap_or_else(|| "sqlite://bot.db".to_string()),
        })
    }

    pub fn is_admin(&self, id: i64) -> bool {
        self.id == id
    }

    /// Текущее время в часовом поясе репетитора.
    pub fn now(&self) -> DateTime<Tz> {
        Utc::now().with_timezone(&self.timezone)
    }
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
