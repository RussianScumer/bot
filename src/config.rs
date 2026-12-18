use anyhow::{Context, Result, anyhow, bail};
use chrono::prelude::*;
use chrono_tz::Tz;
use std::{
    collections::HashMap,
    env,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    str::FromStr,
    sync::{
        Arc, RwLock, RwLockReadGuard, RwLockWriteGuard,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::Mutex;
use url::Url;
use crate::db::Db;
use crate::models::AppSettings;

/// Поведенческие настройки расписания; меняются на лету, без перезапуска.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BehaviorSettings {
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
}

/// Верхняя граница окон напоминаний. Значение сверх неё не имеет смысла: больше
/// горизонта планирования и близко к переполнению арифметики окна.
pub(crate) const MAX_REMINDER_MINUTES: u64 = 30 * 24 * 60;
pub(crate) const MAX_PAYMENT_REMINDER_DAYS: u64 = 365;
pub(crate) const MAX_HOMEWORK_REMINDER_HOURS: u64 = 30 * 24;

pub struct Config {
    /// Снимок поведенческих настроек. Поле публично только ради тестовых литералов:
    /// в обычном коде читать через `behavior()`, писать через `set_behavior`/`update_behavior`.
    pub behavior: RwLock<BehaviorSettings>,
    pub id: i64,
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
    /// Предел файла материала, задания или работы при загрузке из браузера, в МиБ.
    pub lesson_file_max_mb: u64,
    /// Путь к JSON сервисного аккаунта Firebase для push; `None` — push выключен.
    pub fcm_service_account: Option<PathBuf>,
    /// IP-адреса доверенных обратных прокси для ограничения частоты входа.
    pub trusted_proxies: Vec<IpAddr>,
}

impl BehaviorSettings {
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

    /// Строка настроек для базы: те же форматы, что у env (время ЧЧ:ММ, списки
    /// через запятую). Списки уже отсортированы и без повторов их источниками.
    pub fn to_row(&self) -> AppSettings {
        AppSettings {
            digest_time: self.digest_time.map(|at| at.format("%H:%M").to_string()),
            timezone: self.timezone.name().to_string(),
            work_start: self.day_start.format("%H:%M").to_string(),
            work_end: self.day_end.format("%H:%M").to_string(),
            step_minutes: minutes_to_i64("STEP_MINUTES", self.step_minutes),
            lesson_minutes: minutes_to_i64("LESSON_MINUTES", self.lesson_minutes),
            reminder_minutes: self
                .reminders
                .iter()
                .map(|minutes| minutes.to_string())
                .collect::<Vec<_>>()
                .join(","),
            payment_reminder_days: self
                .payment_reminders
                .iter()
                .map(|days| days.to_string())
                .collect::<Vec<_>>()
                .join(","),
            homework_reminder_hours: self
                .homework_reminders
                .iter()
                .map(|hours| hours.to_string())
                .collect::<Vec<_>>()
                .join(","),
        }
    }

    /// Снимок из строки базы: разбор всех колонок теми же парсерами, что у env,
    /// затем общая валидация. Битая строка — ошибка, а не тихий откат на env.
    pub fn from_row(row: AppSettings) -> Result<BehaviorSettings> {
        let settings = BehaviorSettings {
            digest_time: match row.digest_time.as_deref() {
                Some(value) => Some(parse_clock("DIGEST_TIME", value)?),
                None => None,
            },
            timezone: parse_zone("TIMEZONE", &row.timezone)?,
            reminders: parse_list_column("REMINDER_MINUTES", &row.reminder_minutes)?,
            payment_reminders: parse_list_column(
                "PAYMENT_REMINDER_DAYS",
                &row.payment_reminder_days,
            )?,
            homework_reminders: parse_list_column(
                "HOMEWORK_REMINDER_HOURS",
                &row.homework_reminder_hours,
            )?,
            day_start: parse_clock("WORK_START", &row.work_start)?,
            day_end: parse_clock("WORK_END", &row.work_end)?,
            step_minutes: minutes_from_i64("STEP_MINUTES", row.step_minutes)?,
            lesson_minutes: minutes_from_i64("LESSON_MINUTES", row.lesson_minutes)?,
        };
        validate_behavior(&settings)?;
        Ok(settings)
    }

    #[cfg(test)]
    pub fn test_default() -> BehaviorSettings {
        BehaviorSettings {
            digest_time: None,
            timezone: chrono_tz::UTC,
            reminders: Vec::new(),
            payment_reminders: Vec::new(),
            homework_reminders: Vec::new(),
            day_start: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            day_end: NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            step_minutes: 60,
            lesson_minutes: 60,
        }
    }
}

impl Config {
    pub fn from_env() -> Result<Config> {
        let behavior = BehaviorSettings {
            digest_time: match read_optional("DIGEST_TIME")? {
                Some(value) => Some(parse_clock("DIGEST_TIME", &value)?),
                None => None,
            },
            timezone: match read_optional("TIMEZONE")? {
                Some(value) => parse_zone("TIMEZONE", &value)?,
                None => chrono_tz::Europe::Moscow,
            },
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
            day_start: match read_optional("WORK_START")? {
                Some(value) => parse_clock("WORK_START", &value)?,
                None => NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            },
            day_end: match read_optional("WORK_END")? {
                Some(value) => parse_clock("WORK_END", &value)?,
                None => NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            },
            step_minutes: parse_or("STEP_MINUTES", 60, "целым неотрицательным числом минут")?,
            lesson_minutes: parse_or("LESSON_MINUTES", 60, "целым неотрицательным числом минут")?,
        };
        validate_new_behavior(&behavior)?;
        let lesson_file_max_mb = parse_or("LESSON_FILE_MAX_MB", 50, "целым числом мегабайт")?;
        if lesson_file_max_mb == 0 {
            bail!("LESSON_FILE_MAX_MB должен быть больше нуля");
        }

        Ok(Config {
            behavior: RwLock::new(behavior),
            id: parse_required("ADMIN_ID", "числом")?,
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
            lesson_file_max_mb,
            fcm_service_account: read_optional("FCM_SERVICE_ACCOUNT")?.map(PathBuf::from),
            trusted_proxies: parse_trusted_proxies(read_optional("TRUSTED_PROXIES")?.as_deref())?,
        })
    }

    pub fn is_admin(&self, id: i64) -> bool {
        self.id == id
    }

    /// Конфиг кабинета: общие поля копируются, свои — id и снимок настроек.
    pub fn for_tutor(base: &Config, tutor: i64, behavior: BehaviorSettings) -> Config {
        Config {
            behavior: RwLock::new(behavior),
            id: tutor,
            database_url: base.database_url.clone(),
            webapp_url: base.webapp_url.clone(),
            site_url: base.site_url.clone(),
            http_addr: base.http_addr,
            webapp_dir: base.webapp_dir.clone(),
            uploads_dir: base.uploads_dir.clone(),
            lesson_file_max_mb: base.lesson_file_max_mb,
            fcm_service_account: base.fcm_service_account.clone(),
            trusted_proxies: base.trusted_proxies.clone(),
        }
    }

    /// Снимок поведенческих настроек: клон под read-lock.
    pub fn behavior(&self) -> BehaviorSettings {
        self.read_behavior().clone()
    }

    /// Заменяет снимок целиком.
    pub fn set_behavior(&self, settings: BehaviorSettings) {
        *self.write_behavior() = settings;
    }

    /// Правит снимок на месте.
    pub fn update_behavior(&self, f: impl FnOnce(&mut BehaviorSettings)) {
        f(&mut self.write_behavior());
    }

    /// Конфиг с правкой снимка — для тестов.
    pub fn with_behavior(self, f: impl FnOnce(&mut BehaviorSettings)) -> Config {
        self.update_behavior(f);
        self
    }

    fn read_behavior(&self) -> RwLockReadGuard<'_, BehaviorSettings> {
        self.behavior.read().unwrap_or_else(|err| err.into_inner())
    }

    fn write_behavior(&self) -> RwLockWriteGuard<'_, BehaviorSettings> {
        self.behavior.write().unwrap_or_else(|err| err.into_inner())
    }

    /// Снимок: как `BehaviorSettings::now`.
    pub fn now(&self) -> DateTime<Tz> {
        self.behavior().now()
    }

    /// Время из базы (UTC) по местному времени репетитора.
    pub fn local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        self.behavior().local(at)
    }

    /// Страница урока на сайте для репетитора или ученика.
    pub fn lesson_browser_url(&self, lesson_id: i64, tutor: bool) -> Option<Url> {
        let mut url = self.site_url.as_ref().or(self.webapp_url.as_ref())?.clone();
        let route = if tutor { "lesson" } else { "my/lesson" };
        url.set_fragment(Some(&format!("/{route}/{lesson_id}")));
        Some(url)
    }

    /// Предел вложения из браузера в байтах.
    pub fn lesson_file_max(&self) -> usize {
        (self.lesson_file_max_mb as usize).saturating_mul(1024 * 1024)
    }
}

/// Кэш конфигов по кабинетам: один `Arc<Config>` на репетитора. Настройки читаются
/// из базы один раз, `store` — единственная точка их обновления после сохранения:
/// он публикует уже сохранённый снимок и не перечитывает базу. Чтение не засевает
/// строку настроек: её создаёт старт, а отсутствие строки даёт неизменяемый
/// снимок env/старта, а не настройки прежнего кабинета.
///
/// Каждая загрузка получает номер старта; запись публикуется, только если её номер
/// не старше уже опубликованного. Так загрузка, начатая до сохранения настроек,
/// не может завершиться после `store` и вернуть старый снимок.
pub struct Configs {
    base: Arc<Config>,
    /// Снимок env/старта для кабинета без строки настроек. Не меняется вместе с
    /// `base.behavior`: `set_behavior` на базовом конфиге — это настройки
    /// прежнего кабинета, а не умолчание для новых.
    fallback: BehaviorSettings,
    entries: RwLock<HashMap<i64, CachedConfig>>,
    next_version: AtomicU64,
    /// Сериализует сохранение: запись в базу и публикация снимков идут одним
    /// критическим участком, поэтому порядок коммитов совпадает с порядком
    /// публикаций.
    save_lock: Mutex<()>,
    /// Сколько сохранений прямо сейчас ждут `save_lock`. Тестовый зонд: регрессия
    /// на порядок коммита и публикации ждёт, пока второе сохранение встанет
    /// в очередь за мьютексом, а не просто медленно стартует.
    #[cfg(test)]
    save_waiters: std::sync::atomic::AtomicUsize,
}

struct CachedConfig {
    config: Arc<Config>,
    version: u64,
}

impl Configs {
    /// Кэш с fallback из текущего снимка `base`; только для тестов — старт
    /// передаёт env-снимок через `with_fallback`.
    #[cfg(test)]
    pub fn new(base: Arc<Config>) -> Configs {
        let fallback = base.behavior();
        Configs::with_fallback(base, fallback)
    }

    /// Кэш с явным неизменяемым fallback: его получает кабинет, у которого ещё
    /// нет строки настроек. Старт передаёт снимок env до записи настроек
    /// прежнего кабинета в `base`, поэтому `set_behavior` не подменяет умолчание.
    pub(crate) fn with_fallback(base: Arc<Config>, fallback: BehaviorSettings) -> Configs {
        Configs {
            base,
            fallback,
            entries: RwLock::new(HashMap::new()),
            next_version: AtomicU64::new(0),
            save_lock: Mutex::new(()),
            #[cfg(test)]
            save_waiters: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Снимок env/старта: умолчание для кабинета без строки настроек и для
    /// самостоятельной регистрации, независимо от настроек прежнего кабинета.
    pub(crate) fn fallback(&self) -> BehaviorSettings {
        self.fallback.clone()
    }

    /// Конфиг кабинета, которому принадлежит `db`; без кабинета — ошибка `tenant()`.
    pub async fn get(&self, db: &Db) -> Result<Arc<Config>> {
        let tutor = db.tenant()?;
        if let Some(cached) = self.read_entries().get(&tutor) {
            return Ok(cached.config.clone());
        }
        let version = self.start_load();
        let config = Arc::new(self.load(db, tutor).await?);
        Ok(self.publish(tutor, version, config))
    }

    /// Публикует уже сохранённый снимок настроек кабинета, не читая базу: вызывается
    /// после успешной записи, поэтому повторное чтение не может отказать после
    /// коммита. Номер загрузки тот же, что у `get`: более ранняя загрузка,
    /// завершившаяся позже, не перезапишет этот снимок.
    pub fn store(&self, tutor: i64, behavior: BehaviorSettings) -> Arc<Config> {
        let version = self.start_load();
        let config = Arc::new(Config::for_tutor(&self.base, tutor, behavior));
        self.publish(tutor, version, config)
    }

    /// Сохраняет настройки кабинета и публикует их: запись в базу и кэш этого
    /// кабинета — один критический участок. Базовый снимок процесса не
    /// трогается: это fallback env/старта и путь без кабинета. Параллельное
    /// сохранение не может закоммититься, пока предыдущее не опубликовало свой
    /// снимок, поэтому база и память не расходятся. После коммита нет `await`:
    /// вызывающий запускает `save` отдельной задачей, чтобы отмена запроса не
    /// оставила в памяти снимок от проигравшей записи.
    pub async fn save(
        &self,
        db: &Db,
        tutor: i64,
        row: &AppSettings,
        behavior: BehaviorSettings,
    ) -> Result<Arc<Config>> {
        // Тестовый зонд: считается, пока задача стоит в очереди за мьютексом.
        #[cfg(test)]
        self.save_waiters.fetch_add(1, Ordering::SeqCst);
        let _serial = self.save_lock.lock().await;
        #[cfg(test)]
        self.save_waiters.fetch_sub(1, Ordering::SeqCst);
        db.save_app_settings(row).await?;
        Ok(self.store(tutor, behavior))
    }

    /// Сколько сохранений прямо сейчас ждёт `save_lock` (только для тестов).
    #[cfg(test)]
    pub(crate) fn save_waiters(&self) -> usize {
        self.save_waiters.load(Ordering::SeqCst)
    }

    /// Тестовый зонд: держит кэш кабинетов, чтобы `save` остановился после
    /// коммита перед публикацией снимка. Вне тестов не вызывать.
    #[cfg(test)]
    pub(crate) fn lock_entries(&self) -> impl Drop + '_ {
        self.write_entries()
    }

    /// Номер загрузки: больше у той, что начата позже.
    fn start_load(&self) -> u64 {
        self.next_version.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Публикует снимок, если он не старше уже лежащего в кэше. Устаревшая
    /// загрузка возвращает актуальный кэш, а не подменяет его собой.
    fn publish(&self, tutor: i64, version: u64, config: Arc<Config>) -> Arc<Config> {
        let mut entries = self.write_entries();
        if let Some(cached) = entries.get(&tutor) {
            if cached.version > version {
                return cached.config.clone();
            }
        }
        entries.insert(tutor, CachedConfig { config: config.clone(), version });
        config
    }

    async fn load(&self, db: &Db, tutor: i64) -> Result<Config> {
        // Чтение только: отсутствие строки — снимок общей базы, а не запись seed.
        let behavior = match db.app_settings().await? {
            Some(stored) => BehaviorSettings::from_row(stored)?,
            None => self.fallback.clone(),
        };
        Ok(Config::for_tutor(&self.base, tutor, behavior))
    }

    fn read_entries(&self) -> RwLockReadGuard<'_, HashMap<i64, CachedConfig>> {
        self.entries.read().unwrap_or_else(|err| err.into_inner())
    }

    fn write_entries(&self) -> RwLockWriteGuard<'_, HashMap<i64, CachedConfig>> {
        self.entries.write().unwrap_or_else(|err| err.into_inner())
    }
}

/// Время из настроек: формат ЧЧ:ММ.
pub(crate) fn parse_clock(field: &str, value: &str) -> Result<NaiveTime> {
    NaiveTime::parse_from_str(value, "%H:%M").map_err(|_| {
        anyhow!("{field} должен быть временем в формате ЧЧ:ММ, а получено «{value}»")
    })
}

/// Часовой пояс из настроек: имя из базы `chrono-tz`, например `Europe/Moscow`.
pub(crate) fn parse_zone(field: &str, value: &str) -> Result<Tz> {
    value.parse().map_err(|_| {
        anyhow!(
            "{field} должен быть названием часового пояса, например Europe/Moscow, \
             а получено «{value}»"
        )
    })
}

/// Правила расписания, общие для env, строки БД и API.
pub(crate) fn validate_behavior(s: &BehaviorSettings) -> Result<()> {
    if s.day_start >= s.day_end {
        bail!(
            "WORK_START ({}) должен быть раньше WORK_END ({})",
            s.day_start.format("%H:%M"),
            s.day_end.format("%H:%M")
        );
    }
    if s.step_minutes == 0 {
        bail!("STEP_MINUTES должен быть больше нуля");
    }
    if s.lesson_minutes == 0 {
        bail!("LESSON_MINUTES должен быть больше нуля");
    }
    Ok(())
}

/// Пределы для значений, которые задают сейчас: env и сохранение настроек
/// пользователем. Прочитанная строка прежней версии может их превышать и всё
/// равно должна загрузиться: иначе старт и живой конфиг отказывали бы на уже
/// сохранённых данных. Арифметику окон такие значения проходят через
/// `checked_*` в фоновых задачах.
pub(crate) fn validate_new_behavior(s: &BehaviorSettings) -> Result<()> {
    validate_behavior(s)?;
    check_list_max(
        "REMINDER_MINUTES",
        "минут",
        &s.reminders,
        MAX_REMINDER_MINUTES,
    )?;
    check_list_max(
        "PAYMENT_REMINDER_DAYS",
        "дней",
        &s.payment_reminders,
        MAX_PAYMENT_REMINDER_DAYS,
    )?;
    check_list_max(
        "HOMEWORK_REMINDER_HOURS",
        "часов",
        &s.homework_reminders,
        MAX_HOMEWORK_REMINDER_HOURS,
    )?;
    Ok(())
}

/// Список окон не должен содержать значений сверх разумного горизонта: такие
/// значения переполняют сложение времени в фоновых задачах.
fn check_list_max(field: &str, unit: &str, values: &[u64], max: u64) -> Result<()> {
    if let Some(&value) = values.iter().find(|&&value| value > max) {
        bail!("{field} должен содержать значения не больше {max} {unit}, а получено {value}");
    }
    Ok(())
}

/// «1440, 30,5» → [5, 30, 1440]. None, если список пуст или есть не число либо ноль.
pub(crate) fn parse_minutes_list(value: &str) -> Option<Vec<u64>> {
    let mut list = value
        .split(',')
        .map(|item| item.trim().parse().ok().filter(|&m: &u64| m > 0))
        .collect::<Option<Vec<_>>>()?;
    list.sort_unstable();
    list.dedup();
    Some(list)
}

/// Длительность в колонку БД: переполнение i64 — ошибка, а не тихое обрезание.
fn minutes_to_i64(field: &str, value: u64) -> i64 {
    i64::try_from(value).unwrap_or_else(|_| panic!("{field} не помещается в настройки: {value}"))
}

/// Колонка БД в длительность: отрицательное значение — ошибка (ноль ловит
/// `validate_behavior` с прежним текстом).
fn minutes_from_i64(field: &str, value: i64) -> Result<u64> {
    u64::try_from(value)
        .map_err(|_| anyhow!("{field} должен быть больше нуля, а в настройках {value}"))
}

/// Колонка-список в числа: пустая строка, ноль и мусор — ошибка.
fn parse_list_column(field: &str, value: &str) -> Result<Vec<u64>> {
    parse_minutes_list(value).ok_or_else(|| {
        anyhow!(
            "{field} должен быть списком чисел больше нуля через запятую, \
             а в настройках «{value}»"
        )
    })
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

/// Флаг самостоятельной регистрации кабинетов: `PUBLIC_REGISTRATION`.
/// Не задан или пуст — закрыто; открывает только явное `1` или `true`.
/// Одно значение на процесс: `main` передаёт его и боту, и вебу.
pub fn public_registration() -> Result<bool> {
    parse_public_registration(read_optional("PUBLIC_REGISTRATION")?.as_deref())
}

fn parse_public_registration(value: Option<&str>) -> Result<bool> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(false);
    };
    match value.to_ascii_lowercase().as_str() {
        "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        _ => bail!(
            "PUBLIC_REGISTRATION должен быть 1 или 0 (true или false), а получено «{value}»"
        ),
    }
}

/// Доверенные обратные прокси по умолчанию: только loopback.
pub(crate) fn default_trusted_proxies() -> Vec<IpAddr> {
    vec!["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()]
}

/// Список доверенных прокси из `TRUSTED_PROXIES`: пустой — только loopback.
pub(crate) fn parse_trusted_proxies(value: Option<&str>) -> Result<Vec<IpAddr>> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(default_trusted_proxies());
    };
    let mut proxies = Vec::new();
    for entry in value.split(',') {
        let entry = entry.trim();
        match entry.parse::<IpAddr>() {
            Ok(ip) => proxies.push(ip),
            Err(_) => bail!(
                "TRUSTED_PROXIES должен быть списком IP-адресов через запятую, \
                 например 127.0.0.1,::1, а получено «{value}»"
            ),
        }
    }
    Ok(proxies)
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
    fn public_registration_is_closed_by_default() {
        assert!(!parse_public_registration(None).unwrap());
        assert!(!parse_public_registration(Some("")).unwrap());
        assert!(!parse_public_registration(Some("  ")).unwrap());
        assert!(!parse_public_registration(Some("0")).unwrap());
        assert!(!parse_public_registration(Some("false")).unwrap());
    }

    #[test]
    fn public_registration_opens_on_explicit_true() {
        assert!(parse_public_registration(Some("1")).unwrap());
        assert!(parse_public_registration(Some("true")).unwrap());
        assert!(parse_public_registration(Some(" TRUE ")).unwrap());
    }

    #[test]
    fn public_registration_rejects_unknown_values() {
        assert_eq!(
            parse_public_registration(Some("yes")).unwrap_err().to_string(),
            "PUBLIC_REGISTRATION должен быть 1 или 0 (true или false), а получено «yes»"
        );
    }

    #[test]
    fn trusted_proxies_default_and_parse() {
        let loopback: Vec<IpAddr> = [
            "127.0.0.1".parse().unwrap(),
            "::1".parse().unwrap(),
        ]
        .into_iter()
        .collect();
        assert_eq!(parse_trusted_proxies(None).unwrap(), loopback);
        assert_eq!(parse_trusted_proxies(Some("")).unwrap(), loopback);
        assert_eq!(parse_trusted_proxies(Some("   ")).unwrap(), loopback);
        assert_eq!(
            parse_trusted_proxies(Some(" 127.0.0.1 , 10.0.0.5,::1 ")).unwrap(),
            vec![
                "127.0.0.1".parse::<IpAddr>().unwrap(),
                "10.0.0.5".parse::<IpAddr>().unwrap(),
                "::1".parse::<IpAddr>().unwrap(),
            ]
        );
        assert_eq!(
            parse_trusted_proxies(Some("2001:db8::1")).unwrap(),
            vec!["2001:db8::1".parse::<IpAddr>().unwrap()]
        );

        let expected =
            "TRUSTED_PROXIES должен быть списком IP-адресов через запятую, например 127.0.0.1,::1, а получено «{value}»";
        for value in ["not-an-ip", "127.0.0.1,"] {
            assert_eq!(
                parse_trusted_proxies(Some(value)).unwrap_err().to_string(),
                expected.replace("{value}", value)
            );
        }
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

    #[test]
    fn clock_zone_and_behavior_errors() {
        assert_eq!(
            parse_clock("WORK_START", "09:30").unwrap(),
            NaiveTime::from_hms_opt(9, 30, 0).unwrap()
        );
        assert_eq!(
            parse_clock("WORK_START", "25:00").unwrap_err().to_string(),
            "WORK_START должен быть временем в формате ЧЧ:ММ, а получено «25:00»"
        );
        assert_eq!(
            parse_zone("TIMEZONE", "Europe/Moscow").unwrap(),
            chrono_tz::Europe::Moscow
        );
        assert_eq!(
            parse_zone("TIMEZONE", "Марс").unwrap_err().to_string(),
            "TIMEZONE должен быть названием часового пояса, например Europe/Moscow, а получено «Марс»"
        );
        let mut s = BehaviorSettings::test_default();
        s.day_start = s.day_end;
        assert_eq!(
            validate_behavior(&s).unwrap_err().to_string(),
            "WORK_START (21:00) должен быть раньше WORK_END (21:00)"
        );
        let mut s = BehaviorSettings::test_default();
        s.step_minutes = 0;
        assert_eq!(
            validate_behavior(&s).unwrap_err().to_string(),
            "STEP_MINUTES должен быть больше нуля"
        );
        let mut s = BehaviorSettings::test_default();
        s.lesson_minutes = 0;
        assert_eq!(
            validate_behavior(&s).unwrap_err().to_string(),
            "LESSON_MINUTES должен быть больше нуля"
        );
    }

    #[test]
    fn behavior_snapshot_replaces_and_updates() {
        let config = Config {
            behavior: RwLock::new(BehaviorSettings::test_default()),
            id: 1,
            database_url: String::new(),
            webapp_url: None,
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: PathBuf::new(),
            uploads_dir: PathBuf::new(),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: Vec::new(),
        };
        assert_eq!(config.behavior().step_minutes, 60);
        assert_eq!(config.lesson_file_max(), 50 * 1024 * 1024);
        config.update_behavior(|b| b.step_minutes = 30);
        assert_eq!(config.behavior().step_minutes, 30);
        config.set_behavior(BehaviorSettings::test_default());
        assert_eq!(config.behavior().step_minutes, 60);
        config.update_behavior(|b| b.timezone = chrono_tz::Europe::Moscow);
        assert_eq!(config.behavior().timezone, chrono_tz::Europe::Moscow);
        assert_eq!(config.now().timezone(), chrono_tz::Europe::Moscow);
    }

    /// Настройки, которые переживают круг `to_row` → `from_row`: тестовый
    /// умолчанию не годится, его пустые списки пишутся в базу как "" и не читаются.
    fn stored_behavior() -> BehaviorSettings {
        BehaviorSettings {
            reminders: vec![5, 30, 1440],
            payment_reminders: vec![1, 3],
            homework_reminders: vec![3, 24],
            ..BehaviorSettings::test_default()
        }
    }

    fn base_config() -> Config {
        Config {
            behavior: RwLock::new(stored_behavior()),
            id: 1,
            database_url: "sqlite://test".to_string(),
            webapp_url: Some(url::Url::parse("https://app.example.ru").unwrap()),
            site_url: None,
            http_addr: "0.0.0.0:8080".parse().unwrap(),
            webapp_dir: PathBuf::from("/app/webapp"),
            uploads_dir: PathBuf::from("uploads"),
            lesson_file_max_mb: 50,
            fcm_service_account: None,
            trusted_proxies: vec!["10.0.0.5".parse().unwrap()],
        }
    }

    async fn test_db(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-config-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    #[test]
    fn config_for_tutor_has_own_id_and_behavior() {
        let base = base_config();
        let mut behavior = stored_behavior();
        behavior.step_minutes = 45;
        let tutor = Config::for_tutor(&base, 42, behavior);

        assert_eq!(tutor.id, 42);
        assert_eq!(tutor.behavior().step_minutes, 45);
        assert_eq!(base.behavior().step_minutes, 60);
        assert_eq!(base.id, 1);
        assert!(tutor.is_admin(42) && !tutor.is_admin(1));

        // Общие поля скопированы, а не потеряны.
        assert_eq!(tutor.database_url, base.database_url);
        assert_eq!(tutor.webapp_url, base.webapp_url);
        assert_eq!(tutor.site_url, base.site_url);
        assert_eq!(tutor.http_addr, base.http_addr);
        assert_eq!(tutor.webapp_dir, base.webapp_dir);
        assert_eq!(tutor.uploads_dir, base.uploads_dir);
        assert_eq!(tutor.lesson_file_max_mb, base.lesson_file_max_mb);
        assert_eq!(tutor.fcm_service_account, base.fcm_service_account);
        assert_eq!(tutor.trusted_proxies, base.trusted_proxies);

        // Снимки настроек — разные блокировки.
        tutor.update_behavior(|b| b.step_minutes = 30);
        assert_eq!(tutor.behavior().step_minutes, 30);
        assert_eq!(base.behavior().step_minutes, 60);
    }

    #[tokio::test]
    async fn configs_get_requires_scope_and_caches() {
        let (db, path) = test_db("cache").await;
        db.bootstrap_owner(1).await.unwrap();
        let base = Arc::new(base_config());
        let configs = Configs::new(base.clone());

        // Общий дескриптор кабинет не определяет: кэш отказывает, как `tenant()`.
        assert_eq!(
            configs.get(&db).await.err().unwrap().to_string(),
            "запрос без репетитора: нет контекста"
        );

        let scoped = db.scoped(1);
        let first = configs.get(&scoped).await.unwrap();
        assert_eq!(first.id, 1);
        // Строки нет — снимок из base; чтение её не создаёт.
        assert_eq!(first.behavior(), base.behavior());
        assert_eq!(db.app_settings().await.unwrap(), None);
        assert!(Arc::ptr_eq(&first, &configs.get(&scoped).await.unwrap()));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn configs_store_publishes_saved_snapshot() {
        let (db, path) = test_db("store").await;
        db.bootstrap_owner(1).await.unwrap();
        let base = Arc::new(base_config());
        let configs = Configs::new(base.clone());
        let scoped = db.scoped(1);

        let before = configs.get(&scoped).await.unwrap();
        assert_eq!(before.behavior().step_minutes, 60);

        let mut saved = before.behavior();
        saved.step_minutes = 45;
        scoped.save_app_settings(&saved.to_row()).await.unwrap();

        // Без store запись не меняется: кэш не перечитывает базу сам.
        assert!(Arc::ptr_eq(&before, &configs.get(&scoped).await.unwrap()));

        let after = configs.store(1, saved);
        assert_eq!(after.behavior().step_minutes, 45);
        assert_eq!(after.id, 1);
        assert!(Arc::ptr_eq(&after, &configs.get(&scoped).await.unwrap()));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Сохранение меняет кэш только своего кабинета: базовый снимок и чужой
    /// кэш остаются прежними, чужая строка не появляется.
    #[tokio::test]
    async fn settings_save_changes_one_tutor_only() {
        let (db, path) = test_db("save-one").await;
        db.bootstrap_owner(1).await.unwrap();
        let base = Arc::new(base_config());
        let configs = Configs::new(base.clone());

        // Второй кабинет уже в кэше: чужая строка ему не нужна, `Configs::load`
        // отдаёт базовый снимок.
        assert_eq!(
            configs.get(&db.scoped(2)).await.unwrap().behavior().step_minutes,
            60
        );

        let mut behavior = stored_behavior();
        behavior.step_minutes = 45;
        let saved = configs
            .save(&db.scoped(1), 1, &behavior.to_row(), behavior)
            .await
            .unwrap();
        assert_eq!(saved.behavior().step_minutes, 45);
        // Базовый снимок — env/старт, а не кабинет.
        assert_eq!(base.behavior().step_minutes, 60);
        // Кэш сохранённого кабинета обновился, чужой — нет.
        assert_eq!(
            configs.get(&db.scoped(1)).await.unwrap().behavior().step_minutes,
            45
        );
        assert_eq!(
            configs.get(&db.scoped(2)).await.unwrap().behavior().step_minutes,
            60
        );
        assert_eq!(db.scoped(2).app_settings().await.unwrap(), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Старт записывает настройки прежнего кабинета в `base` через `set_behavior`.
    /// Холодный кэш второго кабинета обязан получить env/старт, а не их.
    #[tokio::test]
    async fn cold_tutor_gets_env_fallback_not_legacy_stored_settings() {
        let (db, path) = test_db("cache-env-fallback").await;
        db.bootstrap_owner(1).await.unwrap();
        db.exec_test_sql(
            "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Второй');
             INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Второй', 'active', '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z');",
        )
        .await
        .unwrap();
        let base = Arc::new(base_config());
        let env = base.behavior();
        let configs = Configs::with_fallback(base.clone(), env.clone());

        let mut legacy = stored_behavior();
        legacy.step_minutes = 45;
        db.scoped(1).save_app_settings(&legacy.to_row()).await.unwrap();
        // Как на старте: base получает настройки прежнего кабинета.
        base.set_behavior(legacy);

        assert_eq!(
            configs.get(&db.scoped(1)).await.unwrap().behavior().step_minutes,
            45
        );
        // Второй кабинет без строки: env/старт, а не 45 прежнего кабинета.
        let cold = configs.get(&db.scoped(2)).await.unwrap();
        assert_eq!(cold.behavior().step_minutes, env.step_minutes);
        assert_eq!(cold.behavior().step_minutes, 60);
        // Читатели base по-прежнему видят настройки старого кабинета.
        assert_eq!(base.behavior().step_minutes, 45);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Строка прежней версии с окнами сверх новых пределов должна загружаться
    /// и на старте, и живым кэшем: предел проверяет только новая запись.
    #[tokio::test]
    async fn legacy_oversize_lists_load_at_startup_and_live() {
        let (db, path) = test_db("legacy-oversize").await;
        db.bootstrap_owner(1).await.unwrap();
        let mut legacy = stored_behavior();
        legacy.reminders = vec![MAX_REMINDER_MINUTES + 1];
        legacy.payment_reminders = vec![MAX_PAYMENT_REMINDER_DAYS + 1];
        legacy.homework_reminders = vec![MAX_HOMEWORK_REMINDER_HOURS + 1];
        let row = legacy.to_row();
        // Старт: строка из базы читается теми же парсерами, что env.
        let stored = db.scoped(1).ensure_app_settings(&row).await.unwrap();
        assert_eq!(BehaviorSettings::from_row(stored).unwrap(), legacy);

        // Живой конфиг кабинета: та же строка, без отказа `Configs::get`.
        let configs = Configs::new(Arc::new(base_config()));
        let live = configs.get(&db.scoped(1)).await.unwrap();
        assert_eq!(live.behavior(), legacy);
        // А новая запись тех же значений по-прежнему отклоняется.
        assert!(validate_new_behavior(&legacy).is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Загрузка, начатая раньше `store`, не должна перекрывать новый снимок,
    /// даже если завершилась позже. Порядок задаёт номер старта, а не финиша.
    #[test]
    fn configs_ignore_stale_publication() {
        let base = Arc::new(base_config());
        let configs = Configs::new(base.clone());
        let mut newer = stored_behavior();
        newer.step_minutes = 45;
        let newer = Arc::new(Config::for_tutor(&base, 1, newer));
        let mut older = stored_behavior();
        older.step_minutes = 30;
        let older = Arc::new(Config::for_tutor(&base, 1, older));

        // Старая загрузка стартовала первой, новая — второй; завершаются наоборот.
        let stale = configs.start_load();
        let fresh = configs.start_load();
        assert!(Arc::ptr_eq(
            &configs.publish(1, fresh, newer.clone()),
            &newer
        ));
        assert!(Arc::ptr_eq(&configs.publish(1, stale, older), &newer));
        assert_eq!(configs.read_entries().get(&1).unwrap().version, fresh);
        assert!(Arc::ptr_eq(
            &configs.read_entries().get(&1).unwrap().config,
            &newer
        ));

        // Более поздняя загрузка по-прежнему заменяет снимок.
        let mut latest = stored_behavior();
        latest.step_minutes = 15;
        let latest = Arc::new(Config::for_tutor(&base, 1, latest));
        let latest_version = configs.start_load();
        assert!(Arc::ptr_eq(
            &configs.publish(1, latest_version, latest.clone()),
            &latest
        ));
        assert_eq!(latest.behavior().step_minutes, 15);

        // store получает номер старта: загрузка, начатая до публикации
        // сохранённого снимка, его не перекрывает.
        let stale = configs.start_load();
        let mut saved = stored_behavior();
        saved.step_minutes = 45;
        let stored = configs.store(1, saved);
        let mut old = stored_behavior();
        old.step_minutes = 10;
        assert!(Arc::ptr_eq(
            &configs.publish(1, stale, Arc::new(Config::for_tutor(&base, 1, old))),
            &stored
        ));
        assert_eq!(stored.behavior().step_minutes, 45);
    }

    fn sample_row() -> AppSettings {
        AppSettings {
            digest_time: None,
            timezone: "Europe/Moscow".to_string(),
            work_start: "09:00".to_string(),
            work_end: "21:00".to_string(),
            step_minutes: 60,
            lesson_minutes: 45,
            reminder_minutes: "5,30,1440".to_string(),
            payment_reminder_days: "1,3".to_string(),
            homework_reminder_hours: "3,24".to_string(),
        }
    }

    #[test]
    fn app_settings_round_trip() {
        let mut settings = BehaviorSettings {
            digest_time: None,
            timezone: chrono_tz::Europe::Moscow,
            reminders: vec![5, 30, 1440],
            payment_reminders: vec![1, 3],
            homework_reminders: vec![3, 24],
            day_start: NaiveTime::from_hms_opt(9, 0, 0).unwrap(),
            day_end: NaiveTime::from_hms_opt(21, 0, 0).unwrap(),
            step_minutes: 60,
            lesson_minutes: 45,
        };
        let row = settings.to_row();
        assert_eq!(row, sample_row());
        assert_eq!(BehaviorSettings::from_row(row).unwrap(), settings);

        // digest_time = Some тоже переживает круг и попадает в колонку как ЧЧ:ММ.
        settings.digest_time = Some(NaiveTime::from_hms_opt(21, 0, 0).unwrap());
        let row = settings.to_row();
        assert_eq!(row.digest_time.as_deref(), Some("21:00"));
        assert_eq!(BehaviorSettings::from_row(row).unwrap(), settings);
    }

    #[test]
    fn from_row_rejects_invalid_values() {
        let mut row = sample_row();
        row.work_start = "25:00".to_string();
        assert_eq!(
            BehaviorSettings::from_row(row).unwrap_err().to_string(),
            "WORK_START должен быть временем в формате ЧЧ:ММ, а получено «25:00»"
        );

        let mut row = sample_row();
        row.work_start = "21:00".to_string();
        assert_eq!(
            BehaviorSettings::from_row(row).unwrap_err().to_string(),
            "WORK_START (21:00) должен быть раньше WORK_END (21:00)"
        );

        let mut row = sample_row();
        row.step_minutes = 0;
        assert_eq!(
            BehaviorSettings::from_row(row).unwrap_err().to_string(),
            "STEP_MINUTES должен быть больше нуля"
        );

        let mut row = sample_row();
        row.step_minutes = -5;
        assert_eq!(
            BehaviorSettings::from_row(row).unwrap_err().to_string(),
            "STEP_MINUTES должен быть больше нуля, а в настройках -5"
        );

        let mut row = sample_row();
        row.reminder_minutes = String::new();
        assert_eq!(
            BehaviorSettings::from_row(row).unwrap_err().to_string(),
            "REMINDER_MINUTES должен быть списком чисел больше нуля через запятую, \
             а в настройках «»"
        );

        let mut row = sample_row();
        row.timezone = "Марс".to_string();
        assert_eq!(
            BehaviorSettings::from_row(row).unwrap_err().to_string(),
            "TIMEZONE должен быть названием часового пояса, например Europe/Moscow, а получено «Марс»"
        );
    }

    #[test]
    fn from_row_sorts_and_dedupes_lists() {
        let mut row = sample_row();
        row.reminder_minutes = "1440,30,5,30".to_string();
        row.payment_reminder_days = "3,1".to_string();
        row.homework_reminder_hours = "24, 3, 24".to_string();
        let settings = BehaviorSettings::from_row(row).unwrap();
        assert_eq!(settings.reminders, vec![5, 30, 1440]);
        assert_eq!(settings.payment_reminders, vec![1, 3]);
        assert_eq!(settings.homework_reminders, vec![3, 24]);
    }

    #[test]
    fn reminder_lists_have_a_sensible_maximum() {
        let mut row = sample_row();
        row.reminder_minutes = (MAX_REMINDER_MINUTES + 1).to_string();
        let settings = BehaviorSettings::from_row(row).unwrap();
        assert_eq!(
            validate_new_behavior(&settings).unwrap_err().to_string(),
            format!(
                "REMINDER_MINUTES должен содержать значения не больше \
                 {MAX_REMINDER_MINUTES} минут, а получено {}",
                MAX_REMINDER_MINUTES + 1
            )
        );
        // Строка прежней версии всё равно загружается: предел — только для
        // новых записей, а окна в задачах защищены checked-арифметикой.
        assert_eq!(settings.reminders, vec![MAX_REMINDER_MINUTES + 1]);

        let mut row = sample_row();
        row.payment_reminder_days = (MAX_PAYMENT_REMINDER_DAYS + 1).to_string();
        let settings = BehaviorSettings::from_row(row).unwrap();
        assert_eq!(
            validate_new_behavior(&settings).unwrap_err().to_string(),
            format!(
                "PAYMENT_REMINDER_DAYS должен содержать значения не больше \
                 {MAX_PAYMENT_REMINDER_DAYS} дней, а получено {}",
                MAX_PAYMENT_REMINDER_DAYS + 1
            )
        );
        assert_eq!(
            settings.payment_reminders,
            vec![MAX_PAYMENT_REMINDER_DAYS + 1]
        );

        let mut row = sample_row();
        row.homework_reminder_hours = (MAX_HOMEWORK_REMINDER_HOURS + 1).to_string();
        let settings = BehaviorSettings::from_row(row).unwrap();
        assert_eq!(
            validate_new_behavior(&settings).unwrap_err().to_string(),
            format!(
                "HOMEWORK_REMINDER_HOURS должен содержать значения не больше \
                 {MAX_HOMEWORK_REMINDER_HOURS} часов, а получено {}",
                MAX_HOMEWORK_REMINDER_HOURS + 1
            )
        );
        assert_eq!(
            settings.homework_reminders,
            vec![MAX_HOMEWORK_REMINDER_HOURS + 1]
        );

        // Граница включительна, и тот же валидатор стоит у env и у API.
        let mut at_max = BehaviorSettings::test_default();
        at_max.reminders = vec![MAX_REMINDER_MINUTES];
        at_max.payment_reminders = vec![MAX_PAYMENT_REMINDER_DAYS];
        at_max.homework_reminders = vec![MAX_HOMEWORK_REMINDER_HOURS];
        assert!(validate_new_behavior(&at_max).is_ok());
    }

    #[test]
    #[should_panic(expected = "STEP_MINUTES не помещается в настройки")]
    fn to_row_rejects_overflow() {
        let mut settings = BehaviorSettings::test_default();
        settings.step_minutes = u64::MAX;
        let _ = settings.to_row();
    }
}
