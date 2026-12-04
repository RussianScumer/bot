use anyhow::{Context, Result, anyhow, bail};
use chrono::prelude::*;
use chrono_tz::Tz;
use std::{env, net::SocketAddr, path::PathBuf, str::FromStr};
use url::Url;

pub struct Config {
    pub id: i64,
    /// Когда присылать репетитору ежедневную сводку; `None` — не присылать.
    pub digest_time: Option<NaiveTime>,
    pub timezone: Tz,
    /// За сколько минут до урока напоминать, по возрастанию, без повторов.
    pub reminders: Vec<u64>,
    /// За сколько дней до срока оплаты напоминать ученику, по возрастанию, без повторов.
    pub payment_reminders: Vec<u64>,
    /// За сколько часов до срока ДЗ напоминать ученику, по возрастанию, без повторов.
    pub homework_reminders: Vec<u64>,
    pub day_start: NaiveTime,
    pub day_end: NaiveTime,
    pub step_minutes: u64,
    pub lesson_minutes: u64,
    pub database_url: String,
    /// Адрес веб-приложения (https); `None` — веб-сервер и кнопки выключены.
    pub webapp_url: Option<Url>,
    /// Адрес сайта для входа из браузера (https); `None` — вход по ссылке бота выключен.
    pub site_url: Option<Url>,
    /// Где слушает HTTP-сервер веб-приложения.
    pub http_addr: SocketAddr,
    /// Папка со сборкой веб-приложения.
    pub webapp_dir: PathBuf,
    /// Папка для загруженных файлов (ответы на тесты, материалы).
    pub uploads_dir: PathBuf,
    /// Путь к JSON сервисного аккаунта Firebase для push; `None` — push выключен.
    pub fcm_service_account: Option<PathBuf>,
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
            payment_reminders: match read_optional("PAYMENT_REMINDER_DAYS")? {
                Some(value) => parse_minutes_list(&value).with_context(|| {
                    format!(
                        "PAYMENT_REMINDER_DAYS должен быть списком дней больше нуля через запятую, \
                         например 3,1, а получено «{value}»"
                    )
                })?,
                None => vec![1, 3],
            },
            homework_reminders: match read_optional("HOMEWORK_REMINDER_HOURS")? {
                Some(value) => parse_minutes_list(&value).with_context(|| {
                    format!(
                        "HOMEWORK_REMINDER_HOURS должен быть списком часов больше нуля через запятую, \
                         например 24,3, а получено «{value}»"
                    )
                })?,
                None => vec![3, 24],
            },
            database_url: read_optional("DATABASE_URL")?
                .unwrap_or_else(|| "sqlite://bot.db".to_string()),
            webapp_url: read_optional("WEBAPP_URL")?
                .map(|value| parse_webapp_url(&value))
                .transpose()?,
            site_url: read_optional("SITE_URL")?
                .map(|value| parse_site_url(&value))
                .transpose()?,
            http_addr: parse_or(
                "HTTP_ADDR",
                SocketAddr::from(([0, 0, 0, 0], 8080)),
                "адресом вида 0.0.0.0:8080",
            )?,
            webapp_dir: read_optional("WEBAPP_DIR")?
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/app/webapp")),
            uploads_dir: read_optional("UPLOADS_DIR")?
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("uploads")),
            fcm_service_account: read_optional("FCM_SERVICE_ACCOUNT")?.map(PathBuf::from),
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

/// Адрес веб-приложения: только https, иначе Telegram его не откроет.
fn parse_webapp_url(value: &str) -> Result<Url> {
    let url: Url = parse_value("WEBAPP_URL", value, "адресом вида https://app.example.ru")?;
    if url.scheme() != "https" {
        bail!("WEBAPP_URL должен начинаться с https://, а получено «{value}»");
    }
    Ok(url)
}

/// Адрес сайта для браузерного входа: только https, как WEBAPP_URL.
fn parse_site_url(value: &str) -> Result<Url> {
    let url: Url = parse_value("SITE_URL", value, "адресом вида https://site.example.ru")?;
    if url.scheme() != "https" {
        bail!("SITE_URL должен начинаться с https://, а получено «{value}»");
    }
    Ok(url)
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

    #[test]
    fn payment_reminder_days_list() {
        assert_eq!(parse_minutes_list("3,1"), Some(vec![1, 3]));
        assert_eq!(parse_minutes_list(" 1 , 3,1"), Some(vec![1, 3]));
        assert_eq!(parse_minutes_list("7"), Some(vec![7]));
        assert_eq!(parse_minutes_list(""), None);
        assert_eq!(parse_minutes_list("3,,1"), None);
        assert_eq!(parse_minutes_list("3,0"), None);
        assert_eq!(parse_minutes_list("день"), None);
    }

    #[test]
    fn homework_reminder_hours_list() {
        assert_eq!(parse_minutes_list("24,3"), Some(vec![3, 24]));
        assert_eq!(parse_minutes_list(" 3 , 24,3"), Some(vec![3, 24]));
        assert_eq!(parse_minutes_list("48"), Some(vec![48]));
        assert_eq!(parse_minutes_list(""), None);
        assert_eq!(parse_minutes_list("24,,3"), None);
        assert_eq!(parse_minutes_list("24,0"), None);
        assert_eq!(parse_minutes_list("час"), None);
    }

    #[test]
    fn webapp_url_must_be_https() {
        let url = parse_webapp_url("https://app.vasiavoron.ru").unwrap();
        assert_eq!(url.as_str(), "https://app.vasiavoron.ru/");
        assert!(parse_webapp_url("http://app.vasiavoron.ru").is_err());
        assert!(parse_webapp_url("app.vasiavoron.ru").is_err());
    }

    #[test]
    fn site_url_must_be_https() {
        let url = parse_site_url("https://site.vasiavoron.ru").unwrap();
        assert_eq!(url.as_str(), "https://site.vasiavoron.ru/");
        assert!(parse_site_url("http://site.vasiavoron.ru").is_err());
        assert!(parse_site_url("site.vasiavoron.ru").is_err());
    }
}
