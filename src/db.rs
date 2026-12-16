use crate::invite::{self, InviteError};
use crate::models::{
    AccountRole, AppSettings, AssignmentIdentity, AssignmentInfo, AttemptRefusal, Attendance,
    Consumption, ConsumptionCandidate, ConsumptionHistory, ConsumptionReason, DraftKind, Group,
    HomeworkLesson,
    HomeworkOverdue, HomeworkReminder, HomeworkStudentStatus, Invite, InviteKind, Lesson,
    LessonDetails, LessonWarning, Material, MaterialKind, Parent, Payment, PaymentMode,
    PaymentReceipt, PaymentReminder, PaymentSettings, PaymentStats, PendingConsumption,
    ReceiptRole, ReminderRecipient, RoleConflict, SeriesOption, SignupDraft, SignupRefusal,
    SignupStage, Student, StudentComment, SubmissionStatus, Test, TestAssignment, TestFolder,
    TestSubmission, TestUpload, Tutor, TutorStatus, UpcomingLesson, User, UserRole, WebLogin, Who,
    Work, Workspace,
};
use crate::schedule::Interval;
use crate::web_account::{self, WebAccountError};
use crate::web_login::{self, WebLoginError};
use anyhow::{anyhow, bail, Context, Result};
use chrono::{DateTime, NaiveDate, SubsecRound, TimeDelta, Utc};
use chrono_tz::Tz;
use sqlx::{
    Executor, FromRow, Row, Sqlite, SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteConnection, SqlitePoolOptions},
};
use std::collections::HashSet;
use std::str::FromStr;

/// Время урока в UTC, как оно лежит в базе.
pub type UtcInterval = Interval<DateTime<Utc>>;

#[derive(Clone, Copy)]
pub enum AttachmentSource {
    Materials,
    Homework,
    Works,
}

impl AttachmentSource {
    pub fn from_route(source: &str) -> Option<Self> {
        match source {
            "materials" => Some(Self::Materials),
            "homework" => Some(Self::Homework),
            "works" => Some(Self::Works),
            _ => None,
        }
    }

    fn table(self) -> &'static str {
        match self {
            Self::Materials => "materials",
            Self::Homework => "homework",
            Self::Works => "homework_works",
        }
    }
}

pub enum AttachmentTarget {
    Materials,
    Homework,
    Work(i64),
}

#[derive(Debug, PartialEq, Eq)]
pub struct IncomingAttachment<'a> {
    pub kind: MaterialKind,
    pub file_id: Option<&'a str>,
    pub text: Option<&'a str>,
    pub filename: Option<&'a str>,
    pub size: Option<i64>,
}

pub struct ReplacementFile<'a> {
    pub kind: MaterialKind,
    pub filename: &'a str,
    pub mime: &'a str,
    pub size: i64,
    pub path: &'a str,
    pub text: Option<&'a str>,
}

/// Итог `add_lessons`.
#[derive(Debug)]
pub enum Booking {
    /// Уроки записаны в том порядке, в каком их передали.
    Added(Vec<Lesson>),
    /// Часть времени уже занята, поэтому не записано ничего. Внутри — те из
    /// переданных уроков, что пересеклись с занятыми.
    Conflicts(Vec<UtcInterval>),
}

/// Итог `create_web_student`: ученик и его вход по паролю. `password` — открытый
/// пароль, показывается один раз (ответ создания/сброса или сообщение бота) и не логируется.
#[derive(Debug, Clone)]
pub struct WebStudent {
    pub student: Student,
    pub login: String,
    pub password: String,
}

/// Итог `create_web_parent`: родитель и его вход по паролю. `password` — открытый
/// пароль, показывается один раз (ответ создания/сброса или сообщение бота) и не логируется.
#[derive(Debug, Clone)]
pub struct WebParent {
    pub parent: Parent,
    pub login: String,
    pub password: String,
}

/// Почему сброс пароля репетитором не выполнен.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordResetError {
    /// У пользователя нет входа по паролю.
    NoAccount,
    /// Вход выдан другому кабинету (или прежняя строка не привязана и общая):
    /// пароль меняет только кабинет-владелец.
    Shared,
}

/// Итог принятия приглашения: запись и признак повтора. `replay` выставлен,
/// если ссылку уже принял этот же пользователь до транзакции принятия.
#[derive(Debug)]
pub struct Accepted<T> {
    pub value: T,
    pub replay: bool,
}

/// A viewer identified by its role record (`students.id` / `parents.id`), not by
/// `users.id`. Role rows survive Telegram linking and are not deleted by the app,
/// while a synthetic negative `users.id` can be freed and reused by an unrelated
/// account. Timezone reads and writes must follow the role record to its current
/// owner instead of trusting a possibly recycled `users.id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewerId {
    Student(i64),
    Parent(i64),
}

/// A web session's user and its role records, all read from one SQLite snapshot.
/// Authentication uses this instead of separate reads so a concurrent Telegram
/// link (which moves `students`/`parents`/`sessions` and deletes the synthetic
/// `users` row) cannot pair one account's id with another account's role.
#[derive(Debug, Clone)]
pub struct SessionViewer {
    pub user: User,
    /// `sessions.tutor_id` как есть: `None` — сессия выпущена до привязки к кабинету.
    pub stored_tutor: Option<i64>,
    /// Кабинет, который сессию обслуживает; `None` — не обслуживается.
    pub tutor: Option<i64>,
    pub student: Option<Student>,
    pub parent: Option<Parent>,
}

/// Записи роли пользователя без области кабинета и владелец действующей строки.
/// Единственное чтение людей без области: привязка Telegram ищет web-аккаунт до
/// того, как у него появится кабинет, и уведомляет владельца найденной строки.
///
/// `owner` — владелец строки, которая решает роль (`Role::from_records`):
/// активный ученик важнее активного родителя, иначе выбранная строка.
/// `tutors` — число кабинетов в том же снимке: владелец `NULL` допустим только
/// в базе без кабинетов, иначе это неразличимая догадка.
#[derive(Debug, Clone)]
pub struct IdentityRecords {
    pub student: Option<Student>,
    pub parent: Option<Parent>,
    pub owner: Option<i64>,
    pub tutors: usize,
}

/// Занятое уроком время вместе с id урока: переносимые уроки по id отличаются от чужих.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BusyLesson {
    pub lesson_id: i64,
    pub time: UtcInterval,
}

/// Перенос одного урока для `move_lessons`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LessonMove {
    pub lesson_id: i64,
    /// Начало, которое было у урока, когда репетитор выбирал время.
    pub from: DateTime<Utc>,
    pub to: UtcInterval,
}

/// Правка конца одного урока для `set_lesson_ends`: начало не меняется.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LessonEnd {
    pub lesson_id: i64,
    /// Начало урока, как оно лежит в базе: по нему урок ищется при обновлении.
    pub starts_at: DateTime<Utc>,
    /// Конец, который был у урока, когда репетитор выбирал длительность.
    pub old_end: DateTime<Utc>,
    pub new_end: DateTime<Utc>,
}

/// Частичная правка счёта: `None` — поле не меняется.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PaymentPatch {
    pub paid: Option<bool>,
    pub amount: Option<i64>,
    pub due: Option<NaiveDate>,
    pub lessons: Option<i64>,
}

/// Частичная правка настроек оплаты ученика: `None` — поле не меняется.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StudentPaymentPatch {
    pub individual: Option<PaymentMode>,
    pub group: Option<PaymentMode>,
    pub recipient: Option<ReminderRecipient>,
}

/// Итог `move_lessons`.
#[derive(Debug, PartialEq, Eq)]
pub enum Moving {
    Moved,
    /// Новое время части уроков занято, ничего не перенесено. Внутри — их новое время.
    Conflicts(Vec<UtcInterval>),
    /// Какой-то урок уже не там, где был: его перенесли или отменили, например
    /// повторным нажатием «перенести». Ничего не перенесено.
    Stale,
}

/// Итог `set_test_folder`: тест и папка проверяются в одной транзакции.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderMove {
    /// Тест перенесён в папку или убран из неё.
    Moved,
    /// Теста нет или он чужой.
    TestNotFound,
    /// Папки нет или она чужая.
    FolderNotFound,
}

macro_rules! target_lessons_sql {
    ($condition:literal) => {
        concat!(
            "SELECT l.id, l.starts_at, l.ends_at, l.series_id, l.status,
                    l.student_id, l.group_id, COALESCE(s.name, '👥 ' || g.name) AS title,
                    COALESCE(s.stream_url, g.stream_url) AS stream_url,
                    COALESCE(s.board_url, g.board_url) AS board_url, l.attendance, l.homework_due
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND ? <= l.starts_at
               AND (s.id IS NOT NULL OR g.id IS NOT NULL) AND ",
            $condition,
            " ORDER BY l.starts_at"
        )
    };
}

/// Почему ссылку привязки Telegram нельзя принять.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramLinkError {
    NotFound,
    Used,
    Expired,
    /// У Telegram id уже есть строка ученика, родителя, вход по паролю, другая
    /// роль или кабинет репетитора.
    AlreadyRegistered,
    /// Ссылка выдана в одном кабинете, а web-аккаунт уже не принадлежит ровно
    /// ему одному: слияние перенесло бы членства другого кабинета.
    Shared,
}

/// Почему ссылку привязки Telegram нельзя выдать.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TelegramLinkIssue {
    /// Сессия, которой действовал запрос, больше не принадлежит исходной
    /// личности или кабинету: её отозвали, удалили или освободившийся
    /// синтетический id занял другой аккаунт.
    SessionInvalid,
    /// Источник состоит более чем в одном кабинете: слияние перенесло бы
    /// членства другого.
    Shared,
}

#[derive(Clone)]
pub struct Db {
    pool: SqlitePool,
    /// Кабинет, от имени которого работает дескриптор; `None` — общий.
    owner: Option<i64>,
}

/// Исход провижининга кабинета: готовый результат транзакции или отказ до
/// записи из-за того, что черновик чата уже не подтверждение.
enum Provision {
    Done(Result<Workspace, SignupRefusal>),
    Stale,
}

/// Итог начала мастера регистрации. `Live` — уже есть живая попытка с ревизией и
/// привязкой к сообщению; её нельзя перетирать повторным «Стать репетитором».
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignupStart {
    /// Новая попытка записана; строка — её первый шаг.
    Started(SignupDraft),
    /// Живая попытка оставлена как есть.
    Live(SignupDraft),
    /// Нет строки `users`: создавать черновик некому.
    NoUser,
}

/// Владелец сессии одной строкой запроса: `sessions` и `users` читаются
/// согласованно даже без транзакции.
const SESSION_USER_SQL: &str =
    "SELECT u.id, u.username, u.name FROM sessions s JOIN users u ON u.id = s.user_id
     WHERE s.token_hash = ? AND s.expires_at > ?";

/// Таблицы подрядчика: их строки получили `owner_id` в миграции владельцев.
/// Список закрытый: имена подставляются в SQL только отсюда.
const TENANT_TABLES: [&str; 29] = [
    "students",
    "parents",
    "parent_students",
    "groups",
    "group_members",
    "lessons",
    "reminders_sent",
    "materials",
    "homework",
    "homework_works",
    "homework_submissions",
    "homework_reminders_sent",
    "homework_overdue_sent",
    "material_drafts",
    "invites",
    "tests",
    "test_assignments",
    "test_submissions",
    "test_uploads",
    "payments",
    "payment_receipts",
    "payment_consumptions",
    "payment_reminders_sent",
    "lesson_warnings",
    "student_comments",
    "app_settings",
    "payment_settings",
    "digests_sent",
    "releases_sent",
];

/// Таблицы подрядчика, созданные после миграции владельцев: папки библиотеки
/// тестов появились позже. Владельца их строкам назначает тот же
/// `bootstrap_owner`, иначе папка, созданная в базе без кабинетов, осталась бы
/// невидимой для появившегося репетитора. Проверки прежней схемы (`legacy_db`)
/// этих таблиц не знают: до миграции владельцев их ещё нет.
const POST_OWNER_TABLES: [&str; 1] = ["test_folders"];

/// Все таблицы подрядчика: прежние и поздние. Один список для проверки и
/// назначения владельца в `bootstrap_owner`.
fn tenant_tables() -> impl Iterator<Item = &'static str> {
    TENANT_TABLES.into_iter().chain(POST_OWNER_TABLES)
}

// Общие запросы: не зависят от кабинета и никогда не зовут `tenant()`.
// upsert_user, users, user_by_id, user_by_username, user_timezone, set_user_timezone,
// viewer_timezone, init_viewer_timezone, create_session, session_user,
// session_viewer, delete_session, web_*, create_telegram_link, accept_telegram_link,
// take_web_login, web_login_tutor, upsert_device, devices_of_user, delete_device,
// throttle_check, throttle_record, throttle_clear, can_register.
// `tutors_of_user`, `tutor_row`, `user_role`, `active_tutor`, `set_active_tutor` —
// резолверы: читают членства только чтобы вернуть id кабинета, строк кабинета не отдают.
// `can_register` читает `students`/`parents` без `owner_id` намеренно: членство в
// любом кабинете запрещает новую роль (почему — в его doc-комментарии).
// `invite_scope` и `active_tutors` — маршрутизация приглашения и меню jobs:
// только id/число кабинета, данных учеников не отдают.
// Люди и учебные таблицы (`students`, `parents`, `parent_students`, `groups`,
// `group_members`, `lessons`, `reminders_sent`, `materials`, `homework`,
// `homework_works`, `homework_submissions`, `homework_reminders_sent`,
// `homework_overdue_sent`, `material_drafts`, `student_comments`) со слайса 6
// начинаются с `people_owner()` и фильтруют `owner_id`; `board_url`,
// `set_board_url`, `can_manage_board` и `can_manage_lesson` следуют тому же
// строгому правилу. Библиотека тестов и деньги (`tests`, `test_assignments`,
// `test_submissions`, `test_uploads`, `payments`, `payment_receipts`,
// `payment_consumptions`, `payment_reminders_sent`, `lesson_warnings`,
// `payment_settings`) охвачены так же со слайса 7 задачи 1. Остальные таблицы
// TENANT_TABLES со слайса 7 задачи 2 тоже начинаются с `people_owner()` и
// фильтруют `owner_id`: `app_settings`, `digests_sent`, `releases_sent`.
// `invites` — исключение: создание записывает `owner_id`, а поиск по токену и
// принятие обслуживают владельца строки (NULL — только когда кабинет
// единственный активный), потому что токен глобально уникален.
// Намеренно без области: `can_register`, `tutors_of_user`/`tutors_of_user_on`,
// `active_tutor`/`active_tutor_on`, `invite_scope`, `active_tutors`,
// `accept_telegram_link`, `identity_records` и чтения роли/сессии, принимающие
// кабинет (`role_records`, `session_viewer`).
// `register_tutor` — глобальная запись провижининга: намеренно не зовёт `tenant()`
// и пишет `users`/`tutors`/настройки нового кабинета одной транзакцией `BEGIN IMMEDIATE`.
// `register_tutor_from_draft` — тот же провижининг, но под блокировкой своей
// транзакции проверяет ревизию, шаг и срок черновика и берёт имя с поясом из него.
// `start_signup_draft`, `signup_draft`, `set_signup_name`, `set_signup_timezone`,
// `set_signup_prompt` и `end_signup_draft` — глобальные чтения и записи черновика
// диалога регистрации: намеренно не зовут `tenant()` и строк кабинета не держат.

/// INSERT строки настроек без перезаписи существующей. Один SQL для пула
/// (`ensure_app_settings`) и открытой транзакции (`register_tutor`): вставка
/// нового кабинета и старт прежнего не расходятся.
async fn insert_app_settings<'e, E>(executor: E, owner: Option<i64>, seed: &AppSettings) -> Result<()>
where
    E: Executor<'e, Database = Sqlite>,
{
    sqlx::query(
        "INSERT INTO app_settings (owner_id, digest_time, timezone, work_start, work_end,
             step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
             homework_reminder_hours)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT DO NOTHING",
    )
    .bind(owner)
    .bind(&seed.digest_time)
    .bind(&seed.timezone)
    .bind(&seed.work_start)
    .bind(&seed.work_end)
    .bind(seed.step_minutes)
    .bind(seed.lesson_minutes)
    .bind(&seed.reminder_minutes)
    .bind(&seed.payment_reminder_days)
    .bind(&seed.homework_reminder_hours)
    .execute(executor)
    .await?;
    Ok(())
}

impl Db {
    /// Открывает базу (создаёт файл, если его нет) и применяет миграции.
    pub async fn connect(url: &str) -> Result<Db> {
        let options = SqliteConnectOptions::from_str(url)
            .with_context(|| format!("некорректный адрес базы «{url}»"))?
            .create_if_missing(true);

        let pool = SqlitePoolOptions::new()
            .connect_with(options)
            .await
            .with_context(|| format!("не удалось подключиться к базе «{url}»"))?;

        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .context("не удалось применить миграции")?;

        Ok(Db { pool, owner: None })
    }

    /// Дескриптор кабинета: тот же пул, явный владелец. Вызывают только резолверы
    /// (`bot::context`, `web::auth`), циклы jobs и тесты; id берётся из `tutors`,
    /// а не из запроса.
    pub(crate) fn scoped(&self, owner: i64) -> Db {
        Db { pool: self.pool.clone(), owner: Some(owner) }
    }

    /// Владелец дескриптора. Читается в двух местах: здесь отказ получает
    /// запрос без кабинета, а `create_web_login` записывает кабинет в строку
    /// ссылки входа.
    pub(crate) fn tenant(&self) -> Result<i64> {
        match self.owner {
            Some(owner) => Ok(owner),
            None => bail!("запрос без репетитора: нет контекста"),
        }
    }

    /// Кабинет для записей людей (`students`, `parents`, `groups`). Явный
    /// владелец дескриптора важнее всего; без него единственный активный
    /// кабинет обслуживает прежние вызовы (веб и тесты до слайса 8); база без
    /// кабинетов остаётся в режиме `owner_id IS NULL`; несколько кабинетов —
    /// отказ, потому что угадать владельца нельзя. Параметр запроса сюда не
    /// попадает никогда.
    ///
    /// Читает `tutors` с пула: вызывать до `BEGIN IMMEDIATE`, не через
    /// открытую транзакцию.
    async fn people_owner(&self) -> Result<Option<i64>> {
        if let Some(owner) = self.owner {
            return Ok(Some(owner));
        }
        let tutors: Vec<(i64, TutorStatus)> =
            sqlx::query_as("SELECT id, status FROM tutors ORDER BY id")
                .fetch_all(&self.pool)
                .await?;
        if tutors.is_empty() {
            return Ok(None);
        }
        match sole_active_tutor(&tutors) {
            Some(owner) => Ok(Some(owner)),
            None => bail!("запрос без репетитора: несколько кабинетов"),
        }
    }

    /// Первый кабинет и владелец прежних строк: создаёт репетитора `admin_id`,
    /// если `tutors` пуста, назначает NULL-владельцев единственному репетитору и
    /// записывает роли пользователей. Здесь же получают кабинет прежние
    /// web-аккаунты без привязки (миграция паролей идёт раньше bootstrap и на
    /// прямой пересборке не видит ещё не созданного кабинета). Прежние сессии
    /// отзываются один раз миграцией, а не на каждом старте: иначе новая
    /// законная сессия общего аккаунта удалялась бы при каждом перезапуске.
    /// Повторный вызов идемпотентен; вызывается на каждом старте, пока старые
    /// запросы ещё пишут `owner_id IS NULL`.
    pub async fn bootstrap_owner(&self, admin_id: i64) -> Result<()> {
        let now = Utc::now().trunc_subsecs(0);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let tutor_ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM tutors ORDER BY id")
            .fetch_all(&mut *tx)
            .await?;

        // ADMIN_ID — авторитет обслуживания: стартовать под id, которого нет среди
        // сохранённых кабинетов, нельзя, иначе бот и веб обслужили бы чужой id.
        if !tutor_ids.is_empty() && !tutor_ids.contains(&admin_id) {
            bail!(
                "ADMIN_ID={admin_id} не совпадает с сохранёнными репетиторами {tutor_ids:?}: \
                 кабинет выбирается только из базы, обслуживание с чужим id запрещено; \
                 верните ADMIN_ID к сохранённому значению"
            );
        }

        // `owner` — выбранный кабинет; `created` — имя, если кабинет создан этим вызовом.
        let mut created: Option<String> = None;
        let owner: Option<i64> = match tutor_ids.as_slice() {
            [] => {
                let existing: Option<String> =
                    sqlx::query_scalar("SELECT name FROM users WHERE id = ?")
                        .bind(admin_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                let name = existing
                    .map(|name| name.trim().to_string())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| "Мой кабинет".to_string());
                // Существующую строку не трогаем: username, имя и часовой пояс
                // администратора остаются как были.
                sqlx::query(
                    "INSERT INTO users (id, username, name) VALUES (?, NULL, ?)
                     ON CONFLICT(id) DO NOTHING",
                )
                .bind(admin_id)
                .bind(&name)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT INTO tutors (id, name, status, created_at, activated_at)
                     VALUES (?, ?, 'active', ?, ?)",
                )
                .bind(admin_id)
                .bind(&name)
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await?;
                created = Some(name);
                Some(admin_id)
            }
            [id] => Some(*id),
            ids => {
                let mut empty = Vec::new();
                for table in tenant_tables() {
                    let (total, owned): (i64, i64) = sqlx::query_as::<_, (i64, i64)>(
                        sqlx::AssertSqlSafe(format!(
                            "SELECT COUNT(*), COUNT(owner_id) FROM {table}"
                        )),
                    )
                    .fetch_one(&mut *tx)
                    .await?;
                    if total != owned {
                        empty.push(table);
                    }
                }
                if !empty.is_empty() {
                    bail!(
                        "не могу назначить владельца: в базе несколько репетиторов ({}), \
                         а без owner_id остались строки в таблицах {empty:?}",
                        ids.len()
                    );
                }
                None
            }
        };

        let mut adopted: Vec<(&'static str, u64)> = Vec::new();
        if let Some(owner) = owner {
            for table in tenant_tables() {
                // Имя таблицы — из закрытого списка таблиц подрядчика, данные только через `?`.
                let (total, owned): (i64, i64) = sqlx::query_as::<_, (i64, i64)>(
                    sqlx::AssertSqlSafe(format!(
                        "SELECT COUNT(*), COUNT(owner_id) FROM {table}"
                    )),
                )
                .fetch_one(&mut *tx)
                .await?;
                let updated = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE {table} SET owner_id = ? WHERE owner_id IS NULL"
                )))
                .bind(owner)
                .execute(&mut *tx)
                .await?
                .rows_affected();
                let (total_after, owned_after): (i64, i64) = sqlx::query_as::<_, (i64, i64)>(
                    sqlx::AssertSqlSafe(format!(
                        "SELECT COUNT(*), COUNT(owner_id) FROM {table}"
                    )),
                )
                .fetch_one(&mut *tx)
                .await?;
                if total_after != total {
                    bail!(
                        "назначение владельца изменило число строк в {table}: \
                         было {total}, стало {total_after}"
                    );
                }
                if owned_after != total_after {
                    bail!("после назначения владельца в {table} остались строки без owner_id");
                }
                if updated as i64 != total - owned {
                    bail!(
                        "в {table} обновлено {updated} строк, а без владельца было {}",
                        total - owned
                    );
                }
                adopted.push((table, updated));
            }
        }

        // Роли: репетитор важнее любых членств. При первом обнаружении пары
        // «ученик + родитель» роль — вывод прошлого старта, её нужно снять;
        // у уже помеченного пользователя поддержка могла выбрать роль сама,
        // поэтому повторный старт её не трогает. Роль репетитора не снимается.
        sqlx::query(
            "UPDATE users SET role = 'tutor', legacy_ambiguous = 0
             WHERE id IN (SELECT id FROM tutors)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE users SET
                 role = CASE
                     WHEN legacy_ambiguous = 0 AND role <> 'tutor' THEN NULL
                     ELSE role
                 END,
                 legacy_ambiguous = 1
             WHERE id NOT IN (SELECT id FROM tutors)
               AND EXISTS (SELECT 1 FROM students s WHERE s.user_id = users.id)
               AND EXISTS (SELECT 1 FROM parents p WHERE p.user_id = users.id)",
        )
        .execute(&mut *tx)
        .await?;
        // Один вид членства заполняет роль, только пока пользователь не помечен:
        // исчезнувшая вторая строка не должна решать за поддержку.
        sqlx::query(
            "UPDATE users SET role = 'student'
             WHERE role IS NULL AND legacy_ambiguous = 0
               AND id NOT IN (SELECT id FROM tutors)
               AND EXISTS (SELECT 1 FROM students s WHERE s.user_id = users.id)
               AND NOT EXISTS (SELECT 1 FROM parents p WHERE p.user_id = users.id)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE users SET role = 'parent'
             WHERE role IS NULL AND legacy_ambiguous = 0
               AND id NOT IN (SELECT id FROM tutors)
               AND EXISTS (SELECT 1 FROM parents p WHERE p.user_id = users.id)
               AND NOT EXISTS (SELECT 1 FROM students s WHERE s.user_id = users.id)",
        )
        .execute(&mut *tx)
        .await?;

        // Активный кабинет: только если ещё не выбран; ученик важнее родителя.
        sqlx::query(
            "UPDATE users SET active_tutor_id = (
                 SELECT s.owner_id FROM students s
                 WHERE s.user_id = users.id AND s.active = 1 AND s.owner_id IS NOT NULL
                 ORDER BY s.id LIMIT 1)
             WHERE active_tutor_id IS NULL
               AND EXISTS (SELECT 1 FROM students s
                           WHERE s.user_id = users.id AND s.active = 1
                             AND s.owner_id IS NOT NULL)",
        )
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE users SET active_tutor_id = (
                 SELECT p.owner_id FROM parents p
                 WHERE p.user_id = users.id AND p.active = 1 AND p.owner_id IS NOT NULL
                 ORDER BY p.id LIMIT 1)
             WHERE active_tutor_id IS NULL
               AND NOT EXISTS (SELECT 1 FROM students s
                               WHERE s.user_id = users.id AND s.active = 1
                                 AND s.owner_id IS NOT NULL)
               AND EXISTS (SELECT 1 FROM parents p
                           WHERE p.user_id = users.id AND p.active = 1
                             AND p.owner_id IS NOT NULL)",
        )
        .execute(&mut *tx)
        .await?;

        // Прежние web-аккаунты без кабинета: миграция
        // `web_account_credentials_per_tutor` выполняется до bootstrap, поэтому
        // на прямой пересборке старой базы кабинетов ещё нет и все пароли
        // остаются без владельца. Здесь владельцы уже назначены: пароль
        // привязывается к единственному членству (в любой активности строки —
        // это источник происхождения), а в базе с одним кабинетом — к нему,
        // даже если строк членства нет.
        let pinned_by_membership = sqlx::query(
            "UPDATE web_accounts
             SET tutor_id = (
                 SELECT owner_id FROM (
                     SELECT owner_id FROM students
                     WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
                     UNION
                     SELECT owner_id FROM parents
                     WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
                 )
                 ORDER BY owner_id
                 LIMIT 1
             )
             WHERE tutor_id IS NULL
               AND (
                   SELECT COUNT(DISTINCT owner_id) FROM (
                       SELECT owner_id FROM students
                       WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
                       UNION
                       SELECT owner_id FROM parents
                       WHERE user_id = web_accounts.user_id AND owner_id IS NOT NULL
                   )
               ) = 1",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let pinned_sole = sqlx::query(
            "UPDATE web_accounts
             SET tutor_id = (SELECT id FROM tutors ORDER BY id LIMIT 1)
             WHERE tutor_id IS NULL
               AND (SELECT COUNT(*) FROM tutors) = 1",
        )
        .execute(&mut *tx)
        .await?
        .rows_affected();

        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&mut *tx)
            .await?;
        if !fk.is_empty() {
            bail!(
                "PRAGMA foreign_key_check нашёл {} нарушений после назначения владельца",
                fk.len()
            );
        }
        tx.commit().await?;

        if pinned_by_membership + pinned_sole > 0 {
            log::info!(
                "owner bootstrap: web_accounts: {} паролей привязано к кабинету \
                 ({} по членству, {} единственному кабинету)",
                pinned_by_membership + pinned_sole,
                pinned_by_membership,
                pinned_sole
            );
        }
        if let Some(name) = created {
            log::info!("Создан кабинет {admin_id} «{name}»");
        } else if let Some(owner) = owner {
            log::info!("Кабинет уже есть: {owner}");
        } else {
            log::warn!(
                "В базе {} репетитора(ов), усыновлять NULL-строки не требуется",
                tutor_ids.len()
            );
        }
        if let Some(owner) = owner {
            for (table, updated) in adopted {
                log::info!("owner bootstrap: {table}: {updated} строк -> репетитор {owner}");
            }
        }
        Ok(())
    }

    /// Добавляет пользователя или обновляет username и имя, если он уже есть.
    pub async fn upsert_user(&self, user: &User) -> Result<()> {
        sqlx::query(
            "INSERT INTO users (id, username, name) VALUES (?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET username = excluded.username, name = excluded.name",
        )
        .bind(user.id)
        .bind(&user.username)
        .bind(&user.name)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Часовой пояс пользователя (IANA-имя) или `None`, если он не задан:
    /// ни строки пользователя, ни значения в колонке.
    pub async fn user_timezone(&self, user_id: i64) -> Result<Option<String>> {
        let timezone = sqlx::query_scalar::<_, Option<String>>(
            "SELECT timezone FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?
        .flatten();
        Ok(timezone)
    }

    /// Записывает часовой пояс пользователя. Если строки с таким id нет, ничего
    /// не меняется и ошибки нет.
    pub async fn set_user_timezone(&self, user_id: i64, tz: &str) -> Result<()> {
        sqlx::query("UPDATE users SET timezone = ? WHERE id = ?")
            .bind(tz)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Reads the viewer's zone through its role record: `students`/`parents`
    /// survive Telegram linking, so their id is never handed to another account.
    /// A single join keeps a recycled `users.id` from answering for a stranger.
    pub async fn viewer_timezone(&self, viewer: ViewerId) -> Result<Option<String>> {
        let stored = match viewer {
            ViewerId::Student(id) => sqlx::query_scalar::<_, Option<String>>(
                "SELECT u.timezone FROM students s JOIN users u ON u.id = s.user_id
                 WHERE s.id = ?",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await?,
            ViewerId::Parent(id) => sqlx::query_scalar::<_, Option<String>>(
                "SELECT u.timezone FROM parents p JOIN users u ON u.id = p.user_id
                 WHERE p.id = ?",
            )
            .bind(id)
            .fetch_optional(&self.pool)
            .await?,
        };
        Ok(stored.flatten())
    }

    /// Initializes the viewer's zone through its role record: resolves the owner
    /// inside `BEGIN IMMEDIATE`, writes `tz` only when that owner's stored value
    /// is absent or no longer parses, and returns the zone that won. `None` means
    /// the role record or its user row is missing. Resolving the owner in the same
    /// transaction as the write keeps a concurrent Telegram link from redirecting
    /// the write to a recycled synthetic id, and the write lock makes the first
    /// valid login win over a concurrent device.
    pub async fn init_viewer_timezone(&self, viewer: ViewerId, tz: Tz) -> Result<Option<Tz>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let owner = match viewer {
            ViewerId::Student(id) => sqlx::query_as::<_, (i64, Option<String>)>(
                "SELECT u.id, u.timezone FROM students s JOIN users u ON u.id = s.user_id
                 WHERE s.id = ?",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?,
            ViewerId::Parent(id) => sqlx::query_as::<_, (i64, Option<String>)>(
                "SELECT u.id, u.timezone FROM parents p JOIN users u ON u.id = p.user_id
                 WHERE p.id = ?",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?,
        };
        let Some((user_id, stored)) = owner else {
            return Ok(None);
        };

        if let Some(winner) = stored.as_deref().and_then(|value| value.parse::<Tz>().ok()) {
            tx.commit().await?;
            return Ok(Some(winner));
        }

        sqlx::query("UPDATE users SET timezone = ? WHERE id = ?")
            .bind(tz.name())
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Some(tz))
    }

    /// Снимок всех личностей для тестов: production-чтения людей идут через
    /// `people()`, а глобальный список `users` остаётся только идентичностью.
    #[cfg(test)]
    pub async fn users(&self) -> Result<Vec<User>> {
        let users = sqlx::query_as::<_, User>("SELECT id, username, name FROM users ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        Ok(users)
    }

    /// Люди кабинета для `/users`: ученики и родители, по одной строке на человека.
    /// Членства — данные кабинета, поэтому фильтр берёт `people_owner()`; глобальная
    /// таблица `users` даёт только имя и username. Строки не удаляются, поэтому
    /// бывшие ученики и родители тоже видны.
    pub async fn people(&self) -> Result<Vec<User>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let sql = format!(
            "SELECT u.id, u.username, u.name FROM users u
             WHERE u.id IN (SELECT user_id FROM students WHERE {filter})
                OR u.id IN (SELECT user_id FROM parents WHERE {filter})
             ORDER BY u.name, u.id"
        );
        let mut query = sqlx::query_as::<_, User>(sqlx::AssertSqlSafe(sql));
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        Ok(query.fetch_all(&self.pool).await?)
    }

    pub async fn user_by_id(&self, id: i64) -> Result<Option<User>> {
        let user = sqlx::query_as::<_, User>("SELECT id, username, name FROM users WHERE id = ?")
            .bind(id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(user)
    }

    /// Ищет пользователя по username без учёта регистра; ведущий «@» допускается.
    pub async fn user_by_username(&self, username: &str) -> Result<Option<User>> {
        let username = username.strip_prefix('@').unwrap_or(username);
        let user = sqlx::query_as::<_, User>(
            "SELECT id, username, name FROM users WHERE username = ? COLLATE NOCASE",
        )
        .bind(username)
        .fetch_optional(&self.pool)
        .await?;
        Ok(user)
    }

    /// Роль пользователя и его активный кабинет; `None` — строки `users` нет.
    pub async fn user_role(&self, user_id: i64) -> Result<Option<UserRole>> {
        let role = sqlx::query_as::<_, UserRole>(
            "SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = ?",
        )
        .bind(user_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(role)
    }

    /// Может ли пользователь начать свой кабинет: роли нет, старой пары
    /// «ученик + родитель» нет, строки кабинета нет (любого статуса) и нет ни одной
    /// строки ученика или родителя — в любом кабинете и независимо от `active`.
    ///
    /// Общий запрос: отвечает одним битом о личности и строк кабинетов не отдаёт,
    /// поэтому намеренно читает `students`/`parents` без `owner_id`: членство где
    /// угодно запрещает новую роль. Слайс 6 не должен добавлять сюда `tenant()` —
    /// иначе проверка начнёт отказывать на общем дескрипторе.
    ///
    /// Решение только о показе: право создать кабинет проверяет
    /// `register_tutor` (слайс 9) заново, в своей транзакции.
    pub async fn can_register(&self, user_id: i64) -> Result<bool> {
        let free: i64 = sqlx::query_scalar(
            "SELECT COALESCE((SELECT role IS NULL AND legacy_ambiguous = 0
                              FROM users WHERE id = ?), 1)
                AND NOT EXISTS (SELECT 1 FROM tutors WHERE id = ?)
                AND NOT EXISTS (SELECT 1 FROM students WHERE user_id = ?)
                AND NOT EXISTS (SELECT 1 FROM parents WHERE user_id = ?)",
        )
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .bind(user_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(free != 0)
    }

    /// Строка кабинета по id, включая приостановленный: обслуживание решает
    /// `active_tutor`, а не этот запрос.
    pub async fn tutor_row(&self, tutor_id: i64) -> Result<Option<Tutor>> {
        let tutor = sqlx::query_as::<_, Tutor>(
            "SELECT id, name, status, created_at, activated_at FROM tutors WHERE id = ?",
        )
        .bind(tutor_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(tutor)
    }

    /// Создаёт кабинет репетитора одной транзакцией: либо пользователь, кабинет,
    /// настройки и выбор кабинета записаны целиком, либо ничего. Повтор активного
    /// кабинета — чтение без записи (`created = false`), приостановленный и учётка
    /// с ролью или членством — отказ. Глобальная запись личности: намеренно не
    /// зовёт `tenant()` и перечислена в блоке методов выше.
    pub async fn register_tutor(
        &self,
        user_id: i64,
        user_name: &str,
        workspace_name: &str,
        seed: &AppSettings,
    ) -> Result<Result<Workspace, SignupRefusal>> {
        match self.provision(user_id, user_name, workspace_name, seed, None).await? {
            Provision::Done(result) => Ok(result),
            // Без проверки черновика устареть нечему.
            Provision::Stale => unreachable!("провижининг без черновика не бывает устаревшим"),
        }
    }

    /// Создаёт кабинет из подтверждённого черновика чата: та же транзакция
    /// `BEGIN IMMEDIATE`, но под её блокировкой читается сам черновик — шаг
    /// `confirm`, свежий срок, сообщение и ревизия нажатой кнопки. Имя и часовой
    /// пояс берутся из этой же прочитанной строки, а не из текста до блокировки.
    /// Новое начало, отмена или старое сообщение, успевшие раньше, выигрывают.
    /// `None` — черновик уже не тот, записи не было.
    pub async fn register_tutor_from_draft(
        &self,
        user_id: i64,
        user_name: &str,
        seed: &AppSettings,
        prompt_message_id: i64,
        revision: &str,
    ) -> Result<Option<Result<Workspace, SignupRefusal>>> {
        match self
            .provision(
                user_id,
                user_name,
                "",
                seed,
                Some((prompt_message_id, revision)),
            )
            .await?
        {
            Provision::Done(result) => Ok(Some(result)),
            Provision::Stale => Ok(None),
        }
    }

    async fn provision(
        &self,
        user_id: i64,
        user_name: &str,
        workspace_name: &str,
        seed: &AppSettings,
        draft: Option<(i64, &str)>,
    ) -> Result<Provision> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Время после блокировки: срок черновика проверяется тогда, когда
        // транзакция действительно получила ход, а не до ожидания.
        let now = Utc::now().trunc_subsecs(0);
        let mut workspace_name = workspace_name.to_string();
        let mut seed = seed.clone();
        if let Some((prompt_message_id, revision)) = draft {
            // Снимок попытки читается один раз под блокировкой: имя и пояс ниже
            // пишутся ровно из этой строки, а не из значений, прочитанных до неё.
            let persisted: Option<(Option<String>, Option<String>)> = sqlx::query_as(
                "SELECT name, timezone FROM signup_drafts
                   WHERE user_id = ? AND revision = ? AND stage = 'confirm'
                     AND expires_at > ? AND prompt_message_id = ?",
            )
            .bind(user_id)
            .bind(revision)
            .bind(now)
            .bind(prompt_message_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((Some(name), Some(timezone))) = persisted else {
                return Ok(Provision::Stale);
            };
            workspace_name = name;
            seed.timezone = timezone;
        }
        let user_name = user_name.trim();
        let user_name = if user_name.is_empty() {
            workspace_name.as_str()
        } else {
            user_name
        };

        let status: Option<TutorStatus> =
            sqlx::query_scalar("SELECT status FROM tutors WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        match status {
            Some(TutorStatus::Suspended) => {
                return Ok(Provision::Done(Err(SignupRefusal::Suspended)));
            }
            Some(TutorStatus::Active) => {
                return Ok(Provision::Done(Ok(Workspace {
                    tutor: user_id,
                    created: false,
                })));
            }
            None => {}
        }

        let identity: Option<(Option<AccountRole>, bool)> =
            sqlx::query_as("SELECT role, legacy_ambiguous FROM users WHERE id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some((role, ambiguous)) = identity {
            if ambiguous {
                return Ok(Provision::Done(Err(SignupRefusal::LegacyAmbiguous)));
            }
            if role.is_some() {
                return Ok(Provision::Done(Err(SignupRefusal::ExistingRole)));
            }
        }

        let member: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM students WHERE user_id = ?)
                 OR EXISTS(SELECT 1 FROM parents WHERE user_id = ?)",
        )
        .bind(user_id)
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        if member != 0 {
            return Ok(Provision::Done(Err(SignupRefusal::Membership)));
        }

        // Не `upsert_user`: имя и username существующей строки должны выжить.
        sqlx::query(
            "INSERT INTO users (id, username, name) VALUES (?, NULL, ?)
             ON CONFLICT(id) DO NOTHING",
        )
        .bind(user_id)
        .bind(user_name)
        .execute(&mut *tx)
        .await?;
        match ensure_role(&mut *tx, user_id, AccountRole::Tutor).await? {
            Ok(()) => {}
            Err(RoleConflict::Existing(_)) => {
                return Ok(Provision::Done(Err(SignupRefusal::ExistingRole)));
            }
            Err(RoleConflict::LegacyAmbiguous) => {
                return Ok(Provision::Done(Err(SignupRefusal::LegacyAmbiguous)));
            }
        }

        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (?, ?, 'active', ?, ?)",
        )
        .bind(user_id)
        .bind(&workspace_name)
        .bind(now)
        .bind(now)
        .execute(&mut *tx)
        .await?;
        insert_app_settings(&mut *tx, Some(user_id), &seed).await?;
        sqlx::query("INSERT INTO payment_settings (owner_id) VALUES (?) ON CONFLICT DO NOTHING")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE users SET active_tutor_id = ? WHERE id = ?")
            .bind(user_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(Provision::Done(Ok(Workspace { tutor: user_id, created: true })))
    }

    /// Начинает попытку одной транзакцией: живая строка с ревизией и привязкой
    /// к сообщению не перезаписывается (`Live`), иначе пишется новая (`Started`).
    /// `prompt_message_id` — личное сообщение с нажатой кнопкой начала; `revision`
    /// — одноразовый номер попытки, который несут все её кнопки. Истёкшая или
    /// неполная строка прежней версии заменяется. `NoUser` — нет строки `users`,
    /// поэтому создавать черновик некому.
    pub async fn start_signup_draft(
        &self,
        user_id: i64,
        name: Option<&str>,
        prompt_message_id: i64,
        revision: &str,
        expires_at: DateTime<Utc>,
    ) -> Result<SignupStart> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Время после блокировки: срок прежней попытки проверяется тогда, когда
        // транзакция действительно получила ход, а не до ожидания.
        let now = Utc::now().trunc_subsecs(0);
        let known: Option<i64> = sqlx::query_scalar("SELECT id FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?;
        if known.is_none() {
            tx.commit().await?;
            return Ok(SignupStart::NoUser);
        }
        let current: Option<(
            Option<String>,
            Option<String>,
            SignupStage,
            Option<i64>,
            Option<String>,
            DateTime<Utc>,
        )> = sqlx::query_as(
            "SELECT name, timezone, stage, prompt_message_id, revision, expires_at
               FROM signup_drafts WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((name, timezone, stage, Some(prompt), Some(live), until)) = current {
            if until > now {
                tx.commit().await?;
                return Ok(SignupStart::Live(SignupDraft {
                    name,
                    timezone,
                    stage,
                    prompt_message_id: Some(prompt),
                    revision: Some(live),
                }));
            }
        }
        sqlx::query(
            "INSERT INTO signup_drafts (user_id, name, timezone, stage, expires_at, prompt_message_id, revision)
             VALUES (?, ?, NULL, 'name', ?, ?, ?)
             ON CONFLICT(user_id) DO UPDATE SET
                 name = excluded.name, timezone = NULL, stage = 'name',
                 expires_at = excluded.expires_at,
                 prompt_message_id = excluded.prompt_message_id,
                 revision = excluded.revision",
        )
        .bind(user_id)
        .bind(name)
        .bind(expires_at)
        .bind(prompt_message_id)
        .bind(revision)
        .execute(&mut *tx)
        .await?;
        let draft = sqlx::query_as::<_, SignupDraft>(
            "SELECT name, timezone, stage, prompt_message_id, revision
               FROM signup_drafts WHERE user_id = ?",
        )
        .bind(user_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(SignupStart::Started(draft))
    }

    /// Живой черновик пользователя: строка с неистёкшим сроком, иначе `None`.
    /// Просроченная строка не удаляется — её перезапишет новое начало.
    pub async fn signup_draft(
        &self,
        user_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<SignupDraft>> {
        let draft = sqlx::query_as::<_, SignupDraft>(
            "SELECT name, timezone, stage, prompt_message_id, revision FROM signup_drafts
             WHERE user_id = ? AND expires_at > ?",
        )
        .bind(user_id)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(draft)
    }

    /// Сохраняет имя кабинета и переводит черновик на шаг часового пояса.
    /// Ревизия и `stage` в условии делают старое нажатие «Оставить» на шаге
    /// имени повтором без записи: `false` — черновика нет, он истёк, это другая
    /// попытка или шаг уже другой.
    pub async fn set_signup_name(
        &self,
        user_id: i64,
        revision: &str,
        name: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE signup_drafts SET name = ?, stage = 'timezone', expires_at = ?
             WHERE user_id = ? AND revision = ? AND stage = 'name' AND expires_at > ?",
        )
        .bind(name)
        .bind(expires_at)
        .bind(user_id)
        .bind(revision)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Сохраняет часовой пояс и переводит черновик на подтверждение; та же
    /// защита ревизии, шага и срока, что у `set_signup_name`.
    pub async fn set_signup_timezone(
        &self,
        user_id: i64,
        revision: &str,
        timezone: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE signup_drafts SET timezone = ?, stage = 'confirm', expires_at = ?
             WHERE user_id = ? AND revision = ? AND stage = 'timezone' AND expires_at > ?",
        )
        .bind(timezone)
        .bind(expires_at)
        .bind(user_id)
        .bind(revision)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Привязывает живые кнопки шага к только что отправленному сообщению:
    /// кнопки прежнего сообщения после этого не двигают черновик. Ревизия и
    /// ожидаемый шаг не дают запоздавшей отправке привязаться к новой попытке
    /// или к шагу, который уже сменился. `false` — черновик уже не тот.
    pub async fn set_signup_prompt(
        &self,
        user_id: i64,
        revision: &str,
        stage: SignupStage,
        prompt_message_id: i64,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let result = sqlx::query(
            "UPDATE signup_drafts SET prompt_message_id = ?
             WHERE user_id = ? AND revision = ? AND stage = ? AND expires_at > ?",
        )
        .bind(prompt_message_id)
        .bind(user_id)
        .bind(revision)
        .bind(stage)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Удаляет черновик этой попытки: отмена, отказ провижининга и конец мастера.
    /// Новое начало с другой ревизией не задевается. `false` — удалять было нечего.
    pub async fn end_signup_draft(&self, user_id: i64, revision: &str) -> Result<bool> {
        let result = sqlx::query("DELETE FROM signup_drafts WHERE user_id = ? AND revision = ?")
            .bind(user_id)
            .bind(revision)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Активные кабинеты пользователя в порядке приоритета: сначала ученик с
    /// наименьшим id, затем родитель. Свой кабинет сюда не входит — его даёт
    /// `active_tutor`. Приостановленные кабинеты не возвращаются.
    ///
    /// Переходное правило: пока старые писатели создают строки с `owner_id IS
    /// NULL`, такая строка считается кабинетом, только если в базе ровно один
    /// кабинет и он активен. Несколько кабинетов (в том числе приостановленных)
    /// или единственный приостановленный — NULL не угадывается.
    pub async fn tutors_of_user(&self, user_id: i64) -> Result<Vec<i64>> {
        // Снимок чтения: список кабинетов и членства — по одному состоянию базы.
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let tutors = tutors_of_user_on(&mut *tx, user_id).await?;
        tx.commit().await?;
        Ok(tutors)
    }

    /// Кабинет приглашения для `/start`: вид приглашения, кабинет, в котором его
    /// принимают, и кто уже принял (`used_by`). `None` — токена нет или обслуживать
    /// его кабинет нельзя.
    ///
    /// `invites.owner_id` — авторитет, а не кабинет отправителя. Переходное правило
    /// для старых строк без владельца — как в `tutors_of_user`: кабинет угадывается,
    /// только если он в базе ровно один и активен. Приостановленный кабинет не
    /// обслуживается, поэтому его приглашение не принимается. `used_by` нужен
    /// `/start`, чтобы отличить свой повтор от чужого активного участника.
    pub async fn invite_scope(&self, token: &str) -> Result<Option<(InviteKind, i64, Option<i64>)>> {
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let row: Option<(InviteKind, Option<i64>, Option<TutorStatus>, Option<i64>)> = sqlx::query_as(
            "SELECT i.kind, i.owner_id, t.status, i.used_by
             FROM invites i LEFT JOIN tutors t ON t.id = i.owner_id
             WHERE i.token = ?",
        )
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((kind, stored_owner, status, used_by)) = row else {
            tx.commit().await?;
            return Ok(None);
        };
        let owner = match stored_owner {
            Some(owner) => owner,
            None => {
                let tutors: Vec<(i64, TutorStatus)> =
                    sqlx::query_as("SELECT id, status FROM tutors ORDER BY id")
                        .fetch_all(&mut *tx)
                        .await?;
                let Some(sole) = sole_active_tutor(&tutors) else {
                    tx.commit().await?;
                    return Ok(None);
                };
                sole
            }
        };
        // У строки без владельца единственный кабинет уже проверен как активный.
        let served = stored_owner.is_none() || status == Some(TutorStatus::Active);
        tx.commit().await?;
        Ok(served.then_some((kind, owner, used_by)))
    }

    /// Активные кабинеты в порядке id: меню на старте и циклы jobs (слайс 5).
    /// Общий запрос: строк кабинета не отдаёт.
    pub async fn active_tutors(&self) -> Result<Vec<i64>> {
        let tutors =
            sqlx::query_scalar("SELECT id FROM tutors WHERE status = 'active' ORDER BY id")
                .fetch_all(&self.pool)
                .await?;
        Ok(tutors)
    }

    /// Кабинет, который обслуживает пользователя по правилу 5: свой активный
    /// кабинет, затем сохранённый `active_tutor_id`, затем членства. `None` —
    /// посторонний или приостановленный репетитор.
    ///
    /// Чтение только: роль, кабинеты и членства берутся из одного снимка
    /// (`BEGIN DEFERRED`), но кабинет, выведенный из членств, не записывается.
    /// Явный выбор делает только принятие приглашения (`accept_invite`,
    /// `accept_parent_invite`), в своей транзакции; `set_active_tutor` — тот же
    /// выбор для прямых вызовов. Веб-пути, которые будут резолвить кабинет,
    /// обязаны использовать это чтение и не сохранять выведенный по умолчанию
    /// выбор: он детерминированно получается заново.
    pub async fn active_tutor(&self, user_id: i64) -> Result<Option<i64>> {
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let tutor = active_tutor_on(&mut *tx, user_id).await?;
        tx.commit().await?;
        Ok(tutor)
    }

    /// Записывает активный кабинет пользователя. Принятие приглашения делает это
    /// в своей транзакции (`set_active_tutor_on`), а этот метод нужен прямым
    /// вызовам; кабинет должен существовать и быть активным.
    pub async fn set_active_tutor(&self, user_id: i64, tutor_id: i64) -> Result<()> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        set_active_tutor_on(&mut tx, user_id, tutor_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Делает пользователя учеником (upsert). Если он уже есть в списке,
    /// запись снова становится активной с тем же id и новым именем;
    /// заметка меняется, только если передана новая. Отказ, если у id уже другая
    /// роль или старая пара «ученик + родитель» (`role_conflict`).
    pub async fn add_student(
        &self,
        user_id: i64,
        name: &str,
        note: Option<&str>,
    ) -> Result<Student> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        ensure_role_or_fail(&mut *tx, user_id, AccountRole::Student).await?;
        let student = add_student(&mut *tx, user_id, name, note, owner).await?;
        tx.commit().await?;
        Ok(student)
    }

    /// Сохраняет приглашение с готовым токеном; строка запоминает кабинет,
    /// выписавший ссылку. Токен по-прежнему глобально уникален, а принятие
    /// читает владельца из строки.
    pub async fn create_invite(
        &self,
        token: &str,
        name: &str,
        note: Option<&str>,
        kind: InviteKind,
        created_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<Invite> {
        let owner = self.people_owner().await?;
        let invite = sqlx::query_as::<_, Invite>(
            "INSERT INTO invites (token, name, note, kind, created_at, expires_at, owner_id)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             RETURNING id, token, name, note, kind, created_at, expires_at, used_by",
        )
        .bind(token)
        .bind(name)
        .bind(note)
        .bind(kind)
        .bind(created_at)
        .bind(expires_at)
        .bind(owner)
        .fetch_one(&self.pool)
        .await?;
        Ok(invite)
    }

    /// Приглашение по токену; `None`, если такого нет.
    /// Kind нужен вызывающей стороне, чтобы выбрать способ принятия (ученик или родитель).
    pub async fn invite_by_token(&self, token: &str) -> Result<Option<Invite>> {
        let invite = sqlx::query_as::<_, Invite>(
            "SELECT id, token, name, note, kind, created_at, expires_at, used_by
             FROM invites WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&self.pool)
        .await?;
        Ok(invite)
    }

    /// Принимает приглашение: делает пользователя учеником с именем и заметкой
    /// из приглашения и помечает приглашение использованным.
    ///
    /// Внешний `Result` — сбой базы, внутренний — причина отказа. Ученик добавляется,
    /// приглашение помечается и (для ручки с кабинетом или единственного активного
    /// кабинета без базы кабинетов) `users.active_tutor_id` переключается в одной
    /// транзакции: либо всё, либо ничего. Вторым по той же ссылке нельзя, а
    /// принявший её может повторить до истечения срока: запись
    /// реактивируется с тем же id. Первый раз, повтор и отказ уже активному
    /// участнику определяются в этой же транзакции; `Accepted::replay` говорит,
    /// что ссылка была принята этим пользователем до неё. Чужое использование
    /// и срок ссылки отказывают раньше членства: активный участник по чужой
    /// использованной или просроченной ссылке получает `Used`/`Expired`, а
    /// свежая ссылка ему не тратится. Отказ роли (`role_conflict`) откатывает
    /// и отметку, и выбор кабинета; приглашение остаётся неиспользованным.
    pub async fn accept_invite(
        &self,
        token: &str,
        user_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Result<Accepted<Student>, InviteError>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let invite = sqlx::query_as::<_, InviteWithOwner>(
            "SELECT id, token, name, note, kind, created_at, expires_at, used_by, owner_id
             FROM invites WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(InviteWithOwner { invite, owner_id: stored_owner }) = invite else {
            return Ok(Err(InviteError::NotFound));
        };
        // Родительское приглашение принимается только через accept_parent_invite.
        if invite.kind != InviteKind::Student {
            return Ok(Err(InviteError::NotFound));
        }
        // Кабинет — строка приглашения, а не дескриптор вызывающего: сохранённый
        // владелец должен быть активен, а ручка со своим кабинетом принимает только
        // его приглашение. Приостановленный или неразличимый владелец — не найдено.
        let Some(owner) = invite_owner_on(&mut *tx, stored_owner).await? else {
            return Ok(Err(InviteError::NotFound));
        };
        if self.owner.is_some() && self.owner != owner {
            return Ok(Err(InviteError::NotFound));
        }
        // Сначала состояние самой ссылки, как было в базе до слайса: чужое
        // использование и срок важнее членства, иначе активный участник по
        // чужой использованной или просроченной ссылке услышал бы «уже в
        // списке». Повтор своей ссылки разрешён и не считается «уже в
        // списке»; активному участнику свежая ссылка не тратится. Все решения —
        // по снимку этой транзакции, а не по более раннему чтению вызывающего.
        let replay = invite.used_by == Some(user_id);
        if let Err(err) = invite::check_accepting(&invite, user_id, now) {
            return Ok(Err(err));
        }
        if !replay {
            if let Some(refusal) = active_member_refusal(&mut tx, user_id, owner).await? {
                return Ok(Err(refusal));
            }
        }

        // Как при переносе: условие `used_by` и `rows_affected` не дают принять
        // приглашение чужому или второй раз, даже если проверку выше кто-то обошёл.
        let marked = sqlx::query(
            "UPDATE invites SET used_by = ? WHERE id = ? AND (used_by IS NULL OR used_by = ?)",
        )
        .bind(user_id)
        .bind(invite.id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if marked.rows_affected() == 0 {
            return Ok(Err(InviteError::Used));
        }
        ensure_role_or_fail(&mut *tx, user_id, AccountRole::Student).await?;
        let student = add_student(
            &mut *tx,
            user_id,
            &invite.name,
            invite.note.as_deref(),
            owner,
        )
        .await?;
        // Ручка с кабинетом выбирает его в той же транзакции: ответ и уведомление
        // не могут разойтись с записанным членством. Без кабинета (старые вызовы,
        // база без кабинетов) выбор не пишется — прежняя форма.
        if let Some(tutor) = owner {
            set_active_tutor_on(&mut tx, user_id, tutor).await?;
        }

        tx.commit().await?;
        Ok(Ok(Accepted { value: student, replay }))
    }

    /// Принимает родительское приглашение: делает пользователя родителем с именем
    /// из приглашения и помечает приглашение использованным.
    ///
    /// Внешний `Result` — сбой базы, внутренний — причина отказа. Как `accept_invite`:
    /// `BEGIN IMMEDIATE`, условие `used_by` и `rows_affected` не дают принять
    /// приглашение чужому или второй раз; для ручки с кабинетом
    /// `users.active_tutor_id` переключается в той же транзакции. Принявший его
    /// может повторить до истечения срока: запись реактивируется с тем же id и новым
    /// именем (как `add_student`). Первый раз, повтор и отказ уже активному
    /// участнику определяются в этой же транзакции; `Accepted::replay` говорит,
    /// что ссылка была принята этим пользователем до неё. Чужое использование
    /// и срок ссылки отказывают раньше членства: активный участник по чужой
    /// использованной или просроченной ссылке получает `Used`/`Expired`, а
    /// свежая ссылка ему не тратится. Отказ роли (`role_conflict`) откатывает
    /// и отметку, и выбор кабинета; приглашение остаётся неиспользованным.
    pub async fn accept_parent_invite(
        &self,
        token: &str,
        user_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Result<Accepted<Parent>, InviteError>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let invite = sqlx::query_as::<_, InviteWithOwner>(
            "SELECT id, token, name, note, kind, created_at, expires_at, used_by, owner_id
             FROM invites WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(InviteWithOwner { invite, owner_id: stored_owner }) = invite else {
            return Ok(Err(InviteError::NotFound));
        };
        // Ученическое приглашение принимается только через accept_invite.
        if invite.kind != InviteKind::Parent {
            return Ok(Err(InviteError::NotFound));
        }
        // Как в accept_invite: кабинет берётся из строки приглашения в этой же
        // транзакции; чужой, приостановленный или неразличимый — не найдено.
        let Some(owner) = invite_owner_on(&mut *tx, stored_owner).await? else {
            return Ok(Err(InviteError::NotFound));
        };
        if self.owner.is_some() && self.owner != owner {
            return Ok(Err(InviteError::NotFound));
        }
        // Как в accept_invite: сначала состояние ссылки (чужое использование,
        // срок), затем членство активного участника; повтор своей ссылки
        // разрешён. Всё — по снимку этой транзакции, до отметки и выбора кабинета.
        let replay = invite.used_by == Some(user_id);
        if let Err(err) = invite::check_accepting(&invite, user_id, now) {
            return Ok(Err(err));
        }
        if !replay {
            if let Some(refusal) = active_member_refusal(&mut tx, user_id, owner).await? {
                return Ok(Err(refusal));
            }
        }

        let marked = sqlx::query(
            "UPDATE invites SET used_by = ? WHERE id = ? AND (used_by IS NULL OR used_by = ?)",
        )
        .bind(user_id)
        .bind(invite.id)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
        if marked.rows_affected() == 0 {
            return Ok(Err(InviteError::Used));
        }
        ensure_role_or_fail(&mut *tx, user_id, AccountRole::Parent).await?;
        let parent = add_parent(&mut *tx, user_id, &invite.name, now, owner).await?;
        // Как в accept_invite: выбор кабинета — в этой же транзакции.
        if let Some(tutor) = owner {
            set_active_tutor_on(&mut tx, user_id, tutor).await?;
        }

        tx.commit().await?;
        Ok(Ok(Accepted { value: parent, replay }))
    }

    /// Сохраняет браузерную сессию: в базе только хеш токена, не сам токен.
    /// Кабинет пишется из дескриптора, как в `create_web_login`: без кабинета
    /// остаётся прежняя форма строки (`tutor_id IS NULL`).
    pub async fn create_session(
        &self,
        user_id: i64,
        token_hash: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, tutor_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(token_hash)
        .bind(user_id)
        .bind(self.owner)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Сессия в кабинет дескриптора: проверка «кабинет активен и пользователь в
    /// нём состоит» (`served_tutor_on`, то же правило, что у `session_viewer`) и
    /// запись строки — в одной транзакции `BEGIN IMMEDIATE`. `false` — кабинет
    /// пользователя не обслуживает, строки нет. Общий дескриптор по-прежнему
    /// пишет прежнюю строку без кабинета через `create_session`.
    pub async fn create_tutor_session(
        &self,
        user_id: i64,
        token_hash: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<bool> {
        let tutor = self.tenant()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !served_tutor_on(&mut *tx, tutor, user_id).await? {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, tutor_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(token_hash)
        .bind(user_id)
        .bind(tutor)
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Прямой SQL для тестов: готовит состояние, которое проверки ролей создать
    /// не дают (например, ученик в одном кабинете и родитель в другом).
    #[cfg(test)]
    pub(crate) async fn exec_test_sql(&self, sql: &str) -> Result<()> {
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string()))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Одно число для тестов: проверка, что отказ не оставил строки сессии.
    #[cfg(test)]
    pub(crate) async fn scalar_test_sql(&self, sql: &str) -> Result<i64> {
        Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_string()))
            .fetch_one(&self.pool)
            .await?)
    }

    /// Кабинет ссылки привязки Telegram для тестов: `Some(Some(t))` — выдан
    /// кабинетом `t`, `Some(None)` — прежняя строка без привязки, `None` — нет
    /// такой ссылки.
    #[cfg(test)]
    pub(crate) async fn telegram_link_tutor(&self, token: &str) -> Result<Option<Option<i64>>> {
        let pin = sqlx::query_scalar("SELECT tutor_id FROM telegram_links WHERE token = ?")
            .bind(token)
            .fetch_optional(&self.pool)
            .await?;
        Ok(pin)
    }

    /// Пользователь сессии, пока она не истекла; `None` — неизвестна или истекла.
    pub async fn session_user(&self, token_hash: &str, now: DateTime<Utc>) -> Result<Option<i64>> {
        let user_id = sqlx::query_scalar(
            "SELECT user_id FROM sessions WHERE token_hash = ? AND expires_at > ?",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(user_id)
    }

    /// Владелец сессии, кабинет, который её обслуживает, и записи роли из одного
    /// снимка чтения. `BEGIN DEFERRED` фиксирует снимок на первом чтении:
    /// параллельная привязка Telegram не может подменить `users.id`, записи роли
    /// или кабинет между запросами. `None` — сессия неизвестна, истекла или её
    /// пользователь уже удалён.
    ///
    /// Сессия с `tutor_id IS NULL` резолвится правилом 5 в том же снимке, но
    /// только для неразделённой личности: общая (строки более чем в одном
    /// кабинете, в том числе появившиеся уже после миграции) сессия без
    /// сохранённого кабинета не угадывает владельца и получает `tutor = None`.
    /// Свой кабинет репетитора и прежний единственный кабинет резолвятся как
    /// раньше. Сессия с сохранённым кабинетом обслуживается, только если он
    /// активен и пользователь в нём состоит (свой кабинет — по строке `tutors`);
    /// иначе `tutor = None` и откат к другому кабинету запрещён. Записи роли
    /// читаются только в обслуживаемом кабинете, поэтому ученик одного кабинета
    /// не даёт роли ученика в другом.
    pub async fn session_viewer(
        &self,
        token_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<SessionViewer>> {
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let user = sqlx::query_as::<_, User>(SESSION_USER_SQL)
            .bind(token_hash)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await?;
        let Some(user) = user else {
            return Ok(None);
        };
        // Кабинет строки сессии читается в том же снимке, что и личность.
        let stored_tutor: Option<i64> = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT tutor_id FROM sessions WHERE token_hash = ? AND expires_at > ?",
        )
        .bind(token_hash)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
        let tutor = match stored_tutor {
            Some(tutor) => {
                served_tutor_on(&mut *tx, tutor, user.id)
                    .await?
                    .then_some(tutor)
            }
            None => unbound_tutor_on(&mut *tx, user.id).await?,
        };
        // Роль читается только в обслуживаемом кабинете: иначе ученик одного
        // кабинета дал бы права родителю другого. Без кабинета роли нет.
        let (student, parent) = match tutor {
            Some(tutor) => role_records_on(&mut *tx, tutor, user.id).await?,
            None => (None, None),
        };
        tx.commit().await?;
        Ok(Some(SessionViewer {
            user,
            stored_tutor,
            tutor,
            student,
            parent,
        }))
    }

    /// Записи роли пользователя в кабинете дескриптора: ученик и родитель из
    /// одного снимка. Строка без владельца видна, только пока кабинет в базе
    /// единственный и активен; приоритет ученика над родителем применяет
    /// вызывающий. Общий дескриптор не годится — нужен ровно один кабинет.
    pub async fn role_records(&self, user_id: i64) -> Result<(Option<Student>, Option<Parent>)> {
        let tutor = self.tenant()?;
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let records = role_records_on(&mut *tx, tutor, user_id).await?;
        tx.commit().await?;
        Ok(records)
    }

    /// Удаляет сессию при выходе; отсутствие строки — не ошибка.
    pub async fn delete_session(&self, token_hash: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(token_hash)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Сохраняет FCM-токен устройства: повторная регистрация обновляет владельца
    /// и updated_at; created_at остаётся от первой регистрации.
    pub async fn upsert_device(&self, token: &str, user_id: i64, now: DateTime<Utc>) -> Result<()> {
        sqlx::query(
            "INSERT INTO devices (token, user_id, created_at, updated_at) VALUES (?, ?, ?, ?)
             ON CONFLICT(token) DO UPDATE SET user_id = excluded.user_id, updated_at = excluded.updated_at",
        )
        .bind(token)
        .bind(user_id)
        .bind(now)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// FCM-токены устройств пользователя, в стабильном порядке.
    pub async fn devices_of_user(&self, user_id: i64) -> Result<Vec<String>> {
        let tokens = sqlx::query_scalar("SELECT token FROM devices WHERE user_id = ? ORDER BY token")
            .bind(user_id)
            .fetch_all(&self.pool)
            .await?;
        Ok(tokens)
    }

    /// Удаляет устройство владельца; чужой или отсутствующий токен — не ошибка.
    pub async fn delete_device(&self, token: &str, user_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM devices WHERE token = ? AND user_id = ?")
            .bind(token)
            .bind(user_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Сохраняет одноразовую ссылку входа с готовым токеном (как create_invite) и
    /// кабинет дескриптора: сессию по ней выберет резолвер (слайс 4). Без кабинета
    /// (тесты, старые вызовы) `tutor_id` остаётся NULL — прежняя форма строки.
    pub async fn create_web_login(
        &self,
        token: &str,
        user_id: i64,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO web_logins (token, user_id, tutor_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(token)
        .bind(user_id)
        .bind(self.owner)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Сохраняет одноразовую ссылку привязки Telegram с готовым токеном.
    /// Кабинет пишется из дескриптора, как в `create_web_login`: без кабинета
    /// (тесты и старые вызовы) `tutor_id` остаётся NULL. Принятие такой ссылки
    /// разрешено только в базе без кабинетов или с единственным кабинетом, и
    /// он активен; иначе она не имеет происхождения и отказывает.
    pub async fn create_telegram_link(
        &self,
        token: &str,
        user_id: i64,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO telegram_links (token, user_id, tutor_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(token)
        .bind(user_id)
        .bind(self.owner)
        .bind(now)
        .bind(expires_at)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Выдаёт ссылку привязки только в кабинете дескриптора и только если
    /// источник состоит ровно в нём одном. Проверки сессии, входа по паролю,
    /// членства и кабинета выдачи идут в одной транзакции `BEGIN IMMEDIATE` с
    /// записью строки, поэтому ни членство, ни замена личности не проскочат,
    /// пока ждали ответ Bot API.
    ///
    /// `session_hash` — токен браузерной сессии, которая авторизовала запрос.
    /// Экстрактор разрешил личность и кабинет до ожидания; синтетический
    /// отрицательный `users.id` за это время может быть освобождён и занят
    /// другим аккаунтом. Строка сессии перечитывается здесь: она должна
    /// существовать, не истечь, принадлежать исходному `user_id` и обслуживать
    /// тот же кабинет. Иначе `SessionInvalid` и строка ссылки не пишется.
    pub async fn create_telegram_link_for_member(
        &self,
        token: &str,
        user_id: i64,
        session_hash: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<Result<(), TelegramLinkIssue>> {
        let tutor = self.tenant()?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let session: Option<(i64, Option<i64>)> = sqlx::query_as(
            "SELECT user_id, tutor_id FROM sessions WHERE token_hash = ? AND expires_at > ?",
        )
        .bind(session_hash)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((session_user, stored_tutor)) = session else {
            return Ok(Err(TelegramLinkIssue::SessionInvalid));
        };
        if session_user != user_id {
            return Ok(Err(TelegramLinkIssue::SessionInvalid));
        }
        let scope_ok = match stored_tutor {
            Some(stored) => stored == tutor,
            None => unbound_tutor_on(&mut *tx, user_id).await? == Some(tutor),
        };
        if !scope_ok {
            return Ok(Err(TelegramLinkIssue::SessionInvalid));
        }
        // Ссылка нужна только аккаунту с паролем; проверяем это в той же
        // транзакции, что и запись.
        let account: Option<i64> =
            sqlx::query_scalar("SELECT user_id FROM web_accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        if account != Some(user_id) {
            return Ok(Err(TelegramLinkIssue::SessionInvalid));
        }
        if unique_membership_tutor(&mut *tx, user_id).await? != Some(tutor) {
            return Ok(Err(TelegramLinkIssue::Shared));
        }
        sqlx::query(
            "INSERT INTO telegram_links (token, user_id, tutor_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(token)
        .bind(user_id)
        .bind(tutor)
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok(()))
    }

    /// Принимает ссылку привязки и переносит web-аккаунт на Telegram id в одной
    /// транзакции `BEGIN IMMEDIATE`. Отказы откатывают транзакцию и не тратят токен.
    ///
    /// Порядок важен из-за внешних ключей: сначала upsert `users(tg)`, потом перенос
    /// ссылающихся строк, и только в конце удаление синтетической строки `users(web_id)`.
    ///
    /// Часовой пояс web-строки переносится на Telegram id, если у него он не задан.
    /// `students`/`parents` уникальны в кабинете, но проверка назначения намеренно
    /// общая: любая строка ученика/родителя у Telegram id (даже неактивная) в любом
    /// кабинете — отказ, объединять два аккаунта нельзя.
    ///
    /// Роль web-аккаунта переносится на Telegram id до переноса членств. Телеграм id
    /// с другой ролью, старой неоднозначной парой или строкой `tutors` (в том числе
    /// созданной bootstrap) — отказ `AlreadyRegistered`: привязка не объединяет
    /// аккаунты и не делает репетитора учеником.
    ///
    /// Web-аккаунт из ссылки должен ещё существовать: повторная ссылка после успешной
    /// привязки иначе создала бы сиротскую строку `users(tg)` — такой случай тоже
    /// `NotFound`, откат и целый токен.
    ///
    /// Слияние не должно переносить членство другого кабинета: ссылка обязана
    /// быть выдана в том единственном кабинете, в котором сейчас состоит
    /// web-аккаунт (любая активность строк). Проверка идёт в этой же
    /// `BEGIN IMMEDIATE` транзакции: второе членство, появившееся после выдачи
    /// ссылки, даёт `Shared`, токен не тратится. Прежняя ссылка без кабинета
    /// принимается только в базе без кабинетов или с единственным кабинетом,
    /// и он активен.
    pub async fn accept_telegram_link(
        &self,
        token: &str,
        tg: &User,
        now: DateTime<Utc>,
    ) -> Result<Result<(), TelegramLinkError>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let link = sqlx::query_as::<_, WebLogin>(
            "SELECT token, user_id, created_at, expires_at, used_at
             FROM telegram_links WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(link) = link else {
            return Ok(Err(TelegramLinkError::NotFound));
        };
        if let Err(err) = web_login::check(&link, now) {
            return Ok(Err(match err {
                WebLoginError::NotFound => TelegramLinkError::NotFound,
                WebLoginError::Used => TelegramLinkError::Used,
                WebLoginError::Expired => TelegramLinkError::Expired,
            }));
        }

        // Строка web-аккаунта должна существовать: вторую ссылку на уже
        // объединённый аккаунт нельзя принять и создать сиротскую users(tg).
        let web_user = sqlx::query_scalar::<_, i64>("SELECT id FROM users WHERE id = ?")
            .bind(link.user_id)
            .fetch_optional(&mut *tx)
            .await?;
        if web_user.is_none() {
            return Ok(Err(TelegramLinkError::NotFound));
        }

        // Слияние глобально: оно переносит все членства web-аккаунта на
        // Telegram id. Ссылка обязана прийти из кабинета, который обслуживает
        // ровно это одно членство; проверка повторяется здесь, а не только при
        // выдаче, потому что второе членство могло появиться за время жизни
        // ссылки. Прежняя ссылка без кабинета допустима только в базе без
        // кабинетов или с единственным активным кабинетом — там кросс-кабинетного
        // слияния быть не может.
        let link_tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM telegram_links WHERE token = ?")
                .bind(token)
                .fetch_one(&mut *tx)
                .await?;
        let tutors: Vec<(i64, TutorStatus)> =
            sqlx::query_as("SELECT id, status FROM tutors ORDER BY id")
                .fetch_all(&mut *tx)
                .await?;
        let (rows, owners, owner): (i64, i64, Option<i64>) = sqlx::query_as(
            "SELECT COUNT(*), COUNT(DISTINCT owner_id), MIN(owner_id) FROM (
                 SELECT owner_id FROM students WHERE user_id = ?
                 UNION ALL
                 SELECT owner_id FROM parents WHERE user_id = ?
             )",
        )
        .bind(link.user_id)
        .bind(link.user_id)
        .fetch_one(&mut *tx)
        .await?;
        let scope_ok = if tutors.is_empty() {
            // База без кабинетов: строки без владельца — один прежний мир.
            owners == 0
        } else {
            let sole = sole_active_tutor(&tutors);
            let pin = match link_tutor {
                Some(tutor) => Some(tutor),
                None => sole,
            };
            pin.is_some_and(|tutor| {
                tutors
                    .iter()
                    .any(|(id, status)| *id == tutor && *status == TutorStatus::Active)
                    && ((rows > 0 && owners == 1 && owner == Some(tutor))
                        // Единственный кабинет: прежняя строка без владельца
                        // принадлежит ему по переходному правилу, другого
                        // кабинета для переноса нет.
                        || (owners == 0 && sole == Some(tutor)))
            })
        };
        if !scope_ok {
            return Ok(Err(TelegramLinkError::Shared));
        }

        // Часовой пояс web-аккаунта: переносим его на Telegram id ниже, пока
        // строка users(web_id) ещё существует.
        let web_tz = sqlx::query_scalar::<_, Option<String>>(
            "SELECT timezone FROM users WHERE id = ?",
        )
        .bind(link.user_id)
        .fetch_one(&mut *tx)
        .await?;

        // Роль web-аккаунта. Старая строка без записанной роли выводится из
        // единственного вида членства; оба вида помечают пару как неоднозначную.
        let (stored_role, stored_ambiguous, web_active_tutor): (
            Option<AccountRole>,
            bool,
            Option<i64>,
        ) = sqlx::query_as(
            "SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = ?",
        )
        .bind(link.user_id)
        .fetch_one(&mut *tx)
        .await?;
        let (has_student, has_parent): (bool, bool) = sqlx::query_as(
            "SELECT EXISTS (SELECT 1 FROM students WHERE user_id = ?),
                    EXISTS (SELECT 1 FROM parents WHERE user_id = ?)",
        )
        .bind(link.user_id)
        .bind(link.user_id)
        .fetch_one(&mut *tx)
        .await?;
        let source_role = stored_role.or(match (has_student, has_parent) {
            (true, false) => Some(AccountRole::Student),
            (false, true) => Some(AccountRole::Parent),
            _ => None,
        });
        let source_ambiguous = stored_ambiguous || (has_student && has_parent);

        // Чужой кабинет или уже занятая роль: объединять аккаунты нельзя.
        let destination: Option<(Option<AccountRole>, bool)> = sqlx::query_as(
            "SELECT role, legacy_ambiguous FROM users WHERE id = ?",
        )
        .bind(tg.id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some((role, ambiguous)) = destination {
            if ambiguous
                || role == Some(AccountRole::Tutor)
                || (role.is_some() && role != source_role)
            {
                return Ok(Err(TelegramLinkError::AlreadyRegistered));
            }
        }
        let tutor = sqlx::query_scalar::<_, i64>("SELECT id FROM tutors WHERE id = ?")
            .bind(tg.id)
            .fetch_optional(&mut *tx)
            .await?;
        if tutor.is_some() {
            return Ok(Err(TelegramLinkError::AlreadyRegistered));
        }

        let marked =
            sqlx::query("UPDATE telegram_links SET used_at = ? WHERE token = ? AND used_at IS NULL")
                .bind(now)
                .bind(token)
                .execute(&mut *tx)
                .await?;
        if marked.rows_affected() == 0 {
            return Ok(Err(TelegramLinkError::Used));
        }

        // Любая строка, включая неактивную, блокирует привязку: проверка общая,
        // хотя students/parents теперь уникальны только в своём кабинете.
        let student = sqlx::query_scalar::<_, i64>("SELECT id FROM students WHERE user_id = ?")
            .bind(tg.id)
            .fetch_optional(&mut *tx)
            .await?;
        let parent = sqlx::query_scalar::<_, i64>("SELECT id FROM parents WHERE user_id = ?")
            .bind(tg.id)
            .fetch_optional(&mut *tx)
            .await?;
        let account = sqlx::query_scalar::<_, i64>("SELECT user_id FROM web_accounts WHERE user_id = ?")
            .bind(tg.id)
            .fetch_optional(&mut *tx)
            .await?;
        if student.is_some() || parent.is_some() || account.is_some() {
            return Ok(Err(TelegramLinkError::AlreadyRegistered));
        }

        // Строка Telegram пользователя должна существовать до переноса внешних ключей.
        // Роль переезжает вместе с членствами: без неё связанный ученик снова мог бы
        // получить вторую роль. Чужой выбор кабинета не перезаписываем.
        sqlx::query(
            "INSERT INTO users (id, username, name, role, legacy_ambiguous, active_tutor_id)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET
                 username = excluded.username,
                 name = excluded.name,
                 role = COALESCE(users.role, excluded.role),
                 legacy_ambiguous = excluded.legacy_ambiguous,
                 active_tutor_id = COALESCE(users.active_tutor_id, excluded.active_tutor_id)",
        )
        .bind(tg.id)
        .bind(&tg.username)
        .bind(&tg.name)
        .bind(source_role)
        .bind(source_ambiguous)
        .bind(web_active_tutor)
        .execute(&mut *tx)
        .await?;

        // Пустой пояс Telegram-строки заполняем зоной web-аккаунта; уже заданную
        // зону не перезаписываем. Строка users(web_id) удаляется ниже.
        if let Some(tz) = web_tz {
            sqlx::query("UPDATE users SET timezone = ? WHERE id = ? AND timezone IS NULL")
                .bind(tz)
                .bind(tg.id)
                .execute(&mut *tx)
                .await?;
        }

        sqlx::query("UPDATE students SET user_id = ? WHERE user_id = ?")
            .bind(tg.id)
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE parents SET user_id = ? WHERE user_id = ?")
            .bind(tg.id)
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE web_accounts SET user_id = ? WHERE user_id = ?")
            .bind(tg.id)
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE sessions SET user_id = ? WHERE user_id = ?")
            .bind(tg.id)
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;
        // Чеки, загруженные web-аккаунтом, остаются в истории оплат уже под Telegram id.
        sqlx::query("UPDATE payment_receipts SET uploader_id = ? WHERE uploader_id = ?")
            .bind(tg.id)
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;

        sqlx::query("DELETE FROM web_logins WHERE user_id = ?")
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(link.user_id)
            .execute(&mut *tx)
            .await?;

        tx.commit().await?;
        Ok(Ok(()))
    }

    /// Кабинет одноразовой ссылки входа. `None` — строки нет; `Some(None)` — прежняя
    /// ссылка без кабинета; `Some(Some(t))` — кабинет, в котором ссылку выдали.
    /// Читается до обмена, чтобы вход не открывал сессию в чужом кабинете.
    pub async fn web_login_tutor(&self, token: &str) -> Result<Option<Option<i64>>> {
        let tutor =
            sqlx::query_scalar::<_, Option<i64>>("SELECT tutor_id FROM web_logins WHERE token = ?")
                .bind(token)
                .fetch_optional(&self.pool)
                .await?;
        Ok(tutor)
    }

    /// Обменивает ссылку входа на id пользователя и помечает её использованной.
    ///
    /// Внешний `Result` — сбой базы, внутренний — причина отказа. Как `accept_invite`:
    /// `BEGIN IMMEDIATE`, условие `used_at IS NULL` и `rows_affected` не дают обменять
    /// одну ссылку дважды; отказ откатывает транзакцию и не трогает строку.
    pub async fn take_web_login(
        &self,
        token: &str,
        now: DateTime<Utc>,
    ) -> Result<Result<i64, WebLoginError>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let login = sqlx::query_as::<_, WebLogin>(
            "SELECT token, user_id, created_at, expires_at, used_at
             FROM web_logins WHERE token = ?",
        )
        .bind(token)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(login) = login else {
            return Ok(Err(WebLoginError::NotFound));
        };
        if let Err(err) = web_login::check(&login, now) {
            return Ok(Err(err));
        }

        let marked =
            sqlx::query("UPDATE web_logins SET used_at = ? WHERE token = ? AND used_at IS NULL")
                .bind(now)
                .bind(token)
                .execute(&mut *tx)
                .await?;
        if marked.rows_affected() == 0 {
            return Ok(Err(WebLoginError::Used));
        }

        tx.commit().await?;
        Ok(Ok(login.user_id))
    }

    /// Проверка ограничения частоты ключа: удаляет его строки старше окна и считает
    /// оставшиеся. `Some(retry_seconds)` — попыток не меньше лимита, повторить можно
    /// через столько целых секунд (не меньше одной); `None` — можно пробовать.
    /// Одна транзакция `BEGIN IMMEDIATE`: чистка и подсчёт — по одному состоянию.
    pub async fn throttle_check(
        &self,
        key: &str,
        limit: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<i64>> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let cutoff =
            (now - TimeDelta::minutes(crate::login_throttle::WINDOW_MINUTES)).trunc_subsecs(0);
        sqlx::query("DELETE FROM login_attempts WHERE key = ? AND at < ?")
            .bind(key)
            .bind(cutoff)
            .execute(&mut *tx)
            .await?;
        let (count, first) = sqlx::query_as::<_, (i64, Option<DateTime<Utc>>)>(
            "SELECT COUNT(*), MIN(at) FROM login_attempts WHERE key = ?",
        )
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        let retry = match first {
            Some(first) if count >= limit => Some(
                (first + TimeDelta::minutes(crate::login_throttle::WINDOW_MINUTES) - now)
                    .num_seconds()
                    .max(1),
            ),
            _ => None,
        };
        tx.commit().await?;
        Ok(retry)
    }

    /// Записывает попытку входа под ключом; считаются и успешные попытки.
    pub async fn throttle_record(&self, key: &str, now: DateTime<Utc>) -> Result<()> {
        sqlx::query("INSERT INTO login_attempts (key, at) VALUES (?, ?)")
            .bind(key)
            .bind(now.trunc_subsecs(0))
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Сбрасывает счётчик ключа: успешный вход по паролю.
    pub async fn throttle_clear(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM login_attempts WHERE key = ?")
            .bind(key)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Создаёт ученика без Telegram: синтетический отрицательный id (Telegram id всегда
    /// положительны), активная запись ученика и вход по нормализованному телефону.
    /// Всё в одной транзакции `BEGIN IMMEDIATE`: отказ не оставляет строк. Логин остаётся
    /// занятым навсегда, даже после деактивации ученика. Пароль возвращается один раз.
    ///
    /// Внешний `Result` — сбой базы, внутренний — причина отказа.
    pub async fn create_web_student(
        &self,
        name: &str,
        note: Option<&str>,
        phone: &str,
    ) -> Result<Result<WebStudent, WebAccountError>> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let Some(login) = web_account::normalize_phone(phone) else {
            return Ok(Err(WebAccountError::BadPhone));
        };
        let taken = sqlx::query_scalar::<_, i64>("SELECT user_id FROM web_accounts WHERE login = ?")
            .bind(&login)
            .fetch_optional(&mut *tx)
            .await?;
        if taken.is_some() {
            return Ok(Err(WebAccountError::LoginTaken));
        }

        // Первый веб-ученик получает -1, следующий -2 и так далее; считаем внутри
        // транзакции, чтобы два параллельных создания не взяли один id.
        let user_id = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MIN(id), 0) - 1 FROM users WHERE id < 0",
        )
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query("INSERT INTO users (id, username, name) VALUES (?, NULL, ?)")
            .bind(user_id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        ensure_role_or_fail(&mut *tx, user_id, AccountRole::Student).await?;
        let student = add_student(&mut *tx, user_id, name, note, owner).await?;

        let password = web_account::new_password();
        let password_hash = web_account::hash_password(&password)?;
        // Вход привязан к кабинету, который его выдал: членство в другом
        // кабинете не расширяет действие пароля.
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at, tutor_id)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(&login)
        .bind(&password_hash)
        .bind(Utc::now().trunc_subsecs(0))
        .bind(owner)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(Ok(WebStudent { student, login, password }))
    }

    /// Создаёт родителя без Telegram: синтетический отрицательный id (общая
    /// последовательность с веб-учениками), активная запись родителя и вход
    /// по нормализованному телефону. Всё в одной транзакции `BEGIN IMMEDIATE`:
    /// отказ не оставляет строк. Логин остаётся занятым навсегда, даже после
    /// деактивации родителя. Пароль возвращается один раз.
    ///
    /// Внешний `Result` — сбой базы, внутренний — причина отказа.
    pub async fn create_web_parent(
        &self,
        name: &str,
        phone: &str,
    ) -> Result<Result<WebParent, WebAccountError>> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let Some(login) = web_account::normalize_phone(phone) else {
            return Ok(Err(WebAccountError::BadPhone));
        };
        let taken = sqlx::query_scalar::<_, i64>("SELECT user_id FROM web_accounts WHERE login = ?")
            .bind(&login)
            .fetch_optional(&mut *tx)
            .await?;
        if taken.is_some() {
            return Ok(Err(WebAccountError::LoginTaken));
        }

        // Общая последовательность с веб-учениками: считаем внутри транзакции,
        // чтобы два параллельных создания не взяли один id.
        let user_id = sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(MIN(id), 0) - 1 FROM users WHERE id < 0",
        )
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query("INSERT INTO users (id, username, name) VALUES (?, NULL, ?)")
            .bind(user_id)
            .bind(name)
            .execute(&mut *tx)
            .await?;
        ensure_role_or_fail(&mut *tx, user_id, AccountRole::Parent).await?;
        let parent = add_parent(&mut *tx, user_id, name, Utc::now().trunc_subsecs(0), owner).await?;

        let password = web_account::new_password();
        let password_hash = web_account::hash_password(&password)?;
        // Как у веб-ученика: вход принадлежит выдавшему его кабинету.
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at, tutor_id)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(user_id)
        .bind(&login)
        .bind(&password_hash)
        .bind(Utc::now().trunc_subsecs(0))
        .bind(owner)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;
        Ok(Ok(WebParent { parent, login, password }))
    }

    /// Новый пароль для существующего входа: в базе меняется только хеш.
    /// `NoAccount` — у пользователя нет входа по паролю, ничего не удаляется.
    /// `Shared` — вход выдан другому кабинету или прежняя строка без владельца
    /// общая с другим кабинетом: репетитор не получает пароль, которым можно
    /// войти в чужой кабинет. Владелец входа и проверка членства читаются в той
    /// же транзакции `BEGIN IMMEDIATE`, что и смена хеша; при отказе ничего не
    /// меняется. Успешный сброс отзывает сессии и одноразовые ссылки входа
    /// только выдавшего кабинета (прежние строки без кабинета — по тому же
    /// правилу, что у деактивации). Новый пароль возвращается один раз.
    pub async fn reset_web_password(
        &self,
        user_id: i64,
    ) -> Result<Result<String, PasswordResetError>> {
        let owner = self.people_owner().await?;
        let password = web_account::new_password();
        let password_hash = web_account::hash_password(&password)?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Сначала — есть ли вообще вход: отсутствие входа не должно выглядеть
        // как «пароль меняет только пользователь» из-за чужого членства.
        let pinned: Option<Option<i64>> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(pinned) = pinned else {
            return Ok(Err(PasswordResetError::NoAccount)); // откат: входа нет
        };
        let scope = match pinned {
            Some(pinned) => {
                if Some(pinned) != owner {
                    return Ok(Err(PasswordResetError::Shared));
                }
                // Пароль выдаётся только кабинету, который сейчас обслуживает
                // пользователя: деактивированная строка не получает новый пароль.
                if !served_tutor_on(&mut *tx, pinned, user_id).await? {
                    return Ok(Err(PasswordResetError::Shared));
                }
                Some(pinned)
            }
            None => {
                // Прежняя строка без владельца: безопасно менять только если
                // у пользователя нет доступа в другой кабинет. Уникального
                // владельца закрепляем этой же транзакцией.
                if other_tutor_access_on(&mut *tx, user_id, owner).await? {
                    return Ok(Err(PasswordResetError::Shared));
                }
                if let Some(owner) = owner {
                    sqlx::query(
                        "UPDATE web_accounts SET tutor_id = ? WHERE user_id = ? AND tutor_id IS NULL",
                    )
                    .bind(owner)
                    .bind(user_id)
                    .execute(&mut *tx)
                    .await?;
                }
                owner
            }
        };
        let updated = sqlx::query("UPDATE web_accounts SET password_hash = ? WHERE user_id = ?")
            .bind(&password_hash)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() == 0 {
            return Ok(Err(PasswordResetError::NoAccount)); // откат: входа нет
        }
        revoke_workspace_access(&mut *tx, user_id, scope).await?;
        tx.commit().await?;
        Ok(Ok(password))
    }

    /// Argon2-хеш входа по паролю; None — входа нет.
    pub async fn web_password_hash(&self, user_id: i64) -> Result<Option<String>> {
        let hash = sqlx::query_scalar("SELECT password_hash FROM web_accounts WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(hash)
    }

    /// Смена пароля: новый хеш + отзыв сессий кабинета + новая сессия, одной
    /// BEGIN IMMEDIATE. false — входа нет, вход выдан другому кабинету или
    /// дескриптор не тот, которому он принадлежит: ничего не меняется.
    /// `web_accounts.tutor_id` не перезаписывается, поэтому смена пароля не
    /// может очистить или расширить область входа. Новая сессия пишется только
    /// в кабинет-владелец; сессии другого кабинета (виджет, tma, ссылка бота)
    /// не отзываются.
    pub async fn change_web_password(
        &self,
        user_id: i64,
        password_hash: &str,
        token_hash: &str,
        now: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let pinned: Option<Option<i64>> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(pinned) = pinned else {
            return Ok(false); // откат: у пользователя нет входа по паролю
        };
        if let Some(pinned) = pinned {
            if self.owner != Some(pinned) {
                return Ok(false); // чужой кабинет не меняет область входа
            }
            if !served_tutor_on(&mut *tx, pinned, user_id).await? {
                return Ok(false);
            }
        }
        let updated = sqlx::query("UPDATE web_accounts SET password_hash = ? WHERE user_id = ?")
            .bind(password_hash)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        if updated.rows_affected() == 0 {
            return Ok(false); // откат: у пользователя нет входа по паролю
        }
        let scope = pinned.or(self.owner);
        revoke_workspace_access(&mut *tx, user_id, scope).await?;
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, tutor_id, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(token_hash)
        .bind(user_id)
        .bind(scope)
        .bind(now)
        .bind(expires_at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// `(user_id, password_hash, tutor_id)` по логину; логин уже нормализован
    /// вызывающей стороной. `tutor_id` — кабинет, выдавший вход; `None` —
    /// прежняя строка без владельца.
    pub async fn web_account_by_login(
        &self,
        login: &str,
    ) -> Result<Option<(i64, String, Option<i64>)>> {
        let row = sqlx::query_as::<_, (i64, String, Option<i64>)>(
            "SELECT user_id, password_hash, tutor_id FROM web_accounts WHERE login = ?",
        )
        .bind(login)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    /// Логин входа по паролю для списка учеников; `None` — вход только через Telegram.
    pub async fn login_by_user_id(&self, user_id: i64) -> Result<Option<String>> {
        let login = sqlx::query_scalar("SELECT login FROM web_accounts WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(login)
    }

    /// Логин для карточки человека в этом кабинете: вход виден только кабинету,
    /// который его выдал. `None` — входа нет, он принадлежит другому кабинету
    /// или прежней строке без владельца (fail closed).
    pub async fn login_for_tutor(&self, user_id: i64) -> Result<Option<String>> {
        let owner = self.people_owner().await?;
        let login = sqlx::query_scalar(
            "SELECT login FROM web_accounts WHERE user_id = ? AND tutor_id IS ?",
        )
        .bind(user_id)
        .bind(owner)
        .fetch_optional(&self.pool)
        .await?;
        Ok(login)
    }

    /// Активные ученики кабинета дескриптора, по имени.
    pub async fn active_students(&self) -> Result<Vec<Student>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Student>(sqlx::AssertSqlSafe(format!(
            "SELECT id, user_id, name, note, active, price, lesson_minutes,
                    payment_mode_individual, payment_mode_group, payment_reminder_recipient
             FROM students WHERE active = 1 AND ({filter}) ORDER BY name"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let students = query.fetch_all(&self.pool).await?;
        Ok(students)
    }

    /// Мягкое удаление: строка остаётся, чтобы на неё могли ссылаться уроки.
    /// Ищет по Telegram id пользователя, как и `add_student`. Одной транзакцией
    /// `BEGIN IMMEDIATE` отзывает сессии и одноразовые ссылки входа только этого
    /// кабинета; прежние строки без кабинета — только если у пользователя нет
    /// другого кабинета. Возвращает `false`, если такого активного ученика нет;
    /// повторный вызов ничего не удаляет.
    pub async fn deactivate_student(&self, user_id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut update = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE students SET active = 0 WHERE user_id = ? AND active = 1 AND ({filter})"
        )))
        .bind(user_id);
        if let Some(owner) = owner {
            update = update.bind(owner);
        }
        let result = update.execute(&mut *tx).await?;
        if result.rows_affected() == 0 {
            return Ok(false); // откат: ничего не удаляем при повторном вызове
        }
        revoke_workspace_access(&mut *tx, user_id, owner).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// `None` стирает заметку. Возвращает `false`, если ученика с таким id нет.
    pub async fn update_student_note(&self, id: i64, note: Option<&str>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE students SET note = ? WHERE id = ? AND ({filter})"
        )))
        .bind(note)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Цена занятия в целых рублях; `None` стирает цену.
    /// Возвращает `false`, если ученика с таким id нет.
    pub async fn set_student_price(&self, id: i64, price: Option<i64>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE students SET price = ? WHERE id = ? AND ({filter})"
        )))
        .bind(price)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Длительность занятия в целых минутах; `None` стирает значение.
    /// Возвращает `false`, если ученика с таким id нет.
    pub async fn set_student_lesson_minutes(&self, id: i64, minutes: Option<i64>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE students SET lesson_minutes = ? WHERE id = ? AND ({filter})"
        )))
        .bind(minutes)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Режимы оплаты и получатель напоминаний. `None` — поле не меняется;
    /// `false` — ученика с таким id нет.
    pub async fn update_student_payment_settings(
        &self,
        id: i64,
        patch: &StudentPaymentPatch,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE students SET payment_mode_individual = COALESCE(?, payment_mode_individual),
                payment_mode_group = COALESCE(?, payment_mode_group),
                payment_reminder_recipient = COALESCE(?, payment_reminder_recipient)
             WHERE id = ? AND ({filter})"
        )))
        .bind(patch.individual)
        .bind(patch.group)
        .bind(patch.recipient)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Новая заметка репетитора об ученике в ленте. Текст хранится как передан:
    /// trim и проверка непустоты — на сервисе. Ученик должен принадлежать
    /// кабинету дескриптора: на чужого ученика заметка не пишется.
    /// Возвращает сохранённую заметку.
    pub async fn add_student_comment(
        &self,
        student_id: i64,
        text: &str,
        now: DateTime<Utc>,
    ) -> Result<StudentComment> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, StudentComment>(sqlx::AssertSqlSafe(format!(
            "INSERT INTO student_comments (student_id, text, created_at, owner_id)
             SELECT id, ?, ?, ? FROM students WHERE id = ? AND ({filter})
             RETURNING id, student_id, text, created_at"
        )))
        .bind(text)
        .bind(now.trunc_subsecs(0))
        .bind(owner)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let comment = query.fetch_optional(&self.pool).await?;
        match comment {
            Some(comment) => Ok(comment),
            None => bail!("заметка вне кабинета: ученик {student_id} не принадлежит кабинету"),
        }
    }

    /// Лента заметок об ученике кабинета дескриптора: новые сверху.
    pub async fn student_comments(&self, student_id: i64) -> Result<Vec<StudentComment>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, StudentComment>(sqlx::AssertSqlSafe(format!(
            "SELECT id, student_id, text, created_at FROM student_comments
             WHERE student_id = ? AND ({filter}) ORDER BY id DESC"
        )))
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let comments = query.fetch_all(&self.pool).await?;
        Ok(comments)
    }

    /// Удаляет заметку кабинета дескриптора. `false`, если такой заметки нет.
    pub async fn delete_student_comment(&self, id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM student_comments WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    pub async fn student_by_id(&self, id: i64) -> Result<Option<Student>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Student>(sqlx::AssertSqlSafe(format!(
            "SELECT id, user_id, name, note, active, price, lesson_minutes,
                    payment_mode_individual, payment_mode_group, payment_reminder_recipient
             FROM students WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let student = query.fetch_optional(&self.pool).await?;
        Ok(student)
    }

    /// Ученик по Telegram id пользователя в кабинете дескриптора, активный или нет.
    pub async fn student_by_user_id(&self, user_id: i64) -> Result<Option<Student>> {
        let owner = self.people_owner().await?;
        student_by_user_id_on(&self.pool, user_id, owner).await
    }

    /// Родитель по Telegram id пользователя в кабинете дескриптора, активный или нет.
    pub async fn parent_by_user_id(&self, user_id: i64) -> Result<Option<Parent>> {
        let owner = self.people_owner().await?;
        parent_by_user_id_on(&self.pool, user_id, owner).await
    }

    pub async fn parent_by_id(&self, id: i64) -> Result<Option<Parent>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Parent>(sqlx::AssertSqlSafe(format!(
            "SELECT id, user_id, name, active FROM parents WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let parent = query.fetch_optional(&self.pool).await?;
        Ok(parent)
    }

    /// Записи роли пользователя без области кабинета и владелец выбранной строки.
    /// Единственное чтение людей без области: привязка Telegram выполняется до
    /// того, как у web-аккаунта появится кабинет. Обе строки читаются одним
    /// снимком `BEGIN DEFERRED`; активная строка важнее неактивной, при равенстве —
    /// меньший id. `owner` — владелец ученика, иначе родителя.
    pub async fn identity_records(&self, user_id: i64) -> Result<IdentityRecords> {
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let student = sqlx::query_as::<_, StudentWithOwner>(
            "SELECT id, user_id, name, note, active, price, lesson_minutes,
                    payment_mode_individual, payment_mode_group, payment_reminder_recipient,
                    owner_id
             FROM students WHERE user_id = ? ORDER BY active DESC, id ASC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let parent = sqlx::query_as::<_, ParentWithOwner>(
            "SELECT id, user_id, name, active, owner_id
             FROM parents WHERE user_id = ? ORDER BY active DESC, id ASC LIMIT 1",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await?;
        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        // Роль решает активный ученик, затем активный родитель; обе неактивные
        // строки уведомления не дают, для них остаётся прежний приоритет ученика.
        let owner = match (student.as_ref(), parent.as_ref()) {
            (Some(student), _) if student.student.active => student.owner_id,
            (_, Some(parent)) if parent.parent.active => parent.owner_id,
            (Some(student), _) => student.owner_id,
            (None, Some(parent)) => parent.owner_id,
            (None, None) => None,
        };
        Ok(IdentityRecords {
            student: student.map(|row| row.student),
            parent: parent.map(|row| row.parent),
            owner,
            tutors: tutors as usize,
        })
    }

    /// Активные родители кабинета дескриптора, по имени.
    pub async fn active_parents(&self) -> Result<Vec<Parent>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Parent>(sqlx::AssertSqlSafe(format!(
            "SELECT id, user_id, name, active FROM parents WHERE active = 1 AND ({filter})
             ORDER BY name"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let parents = query.fetch_all(&self.pool).await?;
        Ok(parents)
    }

    /// Мягкое удаление: строка остаётся, чтобы на неё могли ссылаться связки.
    /// Ищет по Telegram id пользователя, как `deactivate_student`. Одной транзакцией
    /// `BEGIN IMMEDIATE` отзывает сессии и одноразовые ссылки входа только этого
    /// кабинета; прежние строки без кабинета — только если у пользователя нет
    /// другого кабинета. Возвращает `false`, если такого активного родителя нет;
    /// повторный вызов ничего не удаляет.
    pub async fn deactivate_parent(&self, user_id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut update = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE parents SET active = 0 WHERE user_id = ? AND active = 1 AND ({filter})"
        )))
        .bind(user_id);
        if let Some(owner) = owner {
            update = update.bind(owner);
        }
        let result = update.execute(&mut *tx).await?;
        if result.rows_affected() == 0 {
            return Ok(false); // откат: ничего не удаляем при повторном вызове
        }
        revoke_workspace_access(&mut *tx, user_id, owner).await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Привязывает ученика к родителю. Идемпотентно: повторная привязка ничего не меняет.
    /// Обе стороны должны принадлежать кабинету дескриптора: чужую пару связка
    /// не создаёт. Проверки «родитель активен / ученик активен» — на сервисе;
    /// несуществующие id отсекает внешний ключ.
    pub async fn link_child(&self, parent_id: i64, student_id: i64) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut check = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM parents p, students s
             WHERE p.id = ? AND s.id = ? AND (p.{filter}) AND (s.{filter})"
        )))
        .bind(parent_id)
        .bind(student_id);
        if let Some(owner) = owner {
            check = check.bind(owner).bind(owner);
        }
        if check.fetch_optional(&self.pool).await?.is_none() {
            bail!(
                "связка вне кабинета: родитель {parent_id} или ученик {student_id}"
            );
        }
        sqlx::query(
            "INSERT INTO parent_students (parent_id, student_id, owner_id) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(parent_id)
        .bind(student_id)
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Отвязывает ученика от родителя. Идемпотентно: отсутствие связки — не ошибка.
    /// Связку чужого кабинета не трогает.
    pub async fn unlink_child(&self, parent_id: i64, student_id: i64) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM parent_students
             WHERE parent_id = ? AND student_id = ? AND (parent_students.{filter})"
        )))
        .bind(parent_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// Активные ученики родителя, по имени.
    pub async fn children_of_parent(&self, parent_id: i64) -> Result<Vec<Student>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Student>(sqlx::AssertSqlSafe(format!(
            "SELECT s.id, s.user_id, s.name, s.note, s.active, s.price, s.lesson_minutes,
                    s.payment_mode_individual, s.payment_mode_group, s.payment_reminder_recipient
             FROM parent_students ps JOIN students s ON s.id = ps.student_id
             WHERE ps.parent_id = ? AND s.active = 1
               AND (ps.{filter}) AND (s.{filter}) ORDER BY s.name"
        )))
        .bind(parent_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let students = query.fetch_all(&self.pool).await?;
        Ok(students)
    }

    /// Telegram id активных родителей ученика: получатели уведомлений о ребёнке.
    pub async fn parents_of_student(&self, student_id: i64) -> Result<Vec<i64>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT p.user_id
             FROM parent_students ps JOIN parents p ON p.id = ps.parent_id
             WHERE ps.student_id = ? AND p.active = 1
               AND (ps.{filter}) AND (p.{filter})
             ORDER BY p.name, p.id"
        )))
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let ids = query.fetch_all(&self.pool).await?;
        Ok(ids)
    }

    /// Занятые интервалы этого кабинета: активные уроки, пересекающиеся с `[from, to)`.
    pub async fn busy_intervals(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<UtcInterval>> {
        let owner = self.people_owner().await?;
        busy_intervals(&self.pool, from, to, owner).await
    }

    /// Активные уроки этого кабинета, пересекающиеся с `[from, to)`, вместе с id.
    pub async fn busy_lessons(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<BusyLesson>> {
        let owner = self.people_owner().await?;
        busy_lessons(&self.pool, from, to, owner).await
    }

    /// Записывает уроки ученику или группе, если ни один не пересекается с уже занятым временем.
    /// Несколько уроков получают общий `series_id` — id первого из них, один урок
    /// остаётся разовым с `NULL`.
    ///
    /// Проверка и вставка идут в одной транзакции: экран подтверждения мог висеть
    /// долго, и за это время время могли занять. Кабинет пишет урок только своему
    /// ученику или группе: чужой владелец или строка без владельца — ошибка, вставки
    /// нет. Владелец урока — кабинет, разрешённый дескриптором.
    pub async fn add_lessons(&self, who: Who, lessons: &[UtcInterval]) -> Result<Booking> {
        let owner = self.people_owner().await?;
        // IMMEDIATE сразу берёт блокировку на запись, поэтому между проверкой
        // и вставкой никто другой урок не запишет.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let mut conflicts = Vec::new();
        for lesson in lessons {
            // Транзакция передаётся перезаимствованием: `&mut *tx` даёт `&mut SqliteConnection`,
            // а `tx` остаётся у нас для следующих запросов и commit.
            if !busy_intervals(&mut *tx, lesson.start, lesson.end, owner)
                .await?
                .is_empty()
            {
                conflicts.push(*lesson);
            }
        }
        if !conflicts.is_empty() {
            // Выходим без commit: Drop у `tx` откатит транзакцию сам.
            return Ok(Booking::Conflicts(conflicts));
        }

        let (student_id, group_id) = match who {
            Who::Student(id) => (Some(id), None),
            Who::Group(id) => (None, Some(id)),
        };
        // Новый урок получает владельца кабинета, который его записывает: явный
        // владелец дескриптора или единственный активный кабинет. Строка ученика или
        // группы должна быть того же владельца, иначе урок не создаётся.
        let target_owner = match who {
            Who::Student(id) => {
                sqlx::query_scalar::<_, Option<i64>>("SELECT owner_id FROM students WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?
            }
            Who::Group(id) => {
                sqlx::query_scalar::<_, Option<i64>>("SELECT owner_id FROM groups WHERE id = ?")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?
            }
        }
        .flatten();
        // Кабинет записывает урок только своему ученику или группе: устаревшая или
        // подделанная кнопка не должна создавать урок в чужом кабинете. Ученик или
        // группа без владельца под активным кабинетом — тоже чужой: bootstrap
        // такие строки не оставляет.
        if target_owner != owner {
            bail!(
                "урок вне кабинета: ученик или группа другого кабинета или без владельца"
            );
        }
        let mut added = Vec::with_capacity(lessons.len());
        for lesson in lessons {
            let lesson = sqlx::query_as::<_, Lesson>(
                "INSERT INTO lessons (student_id, group_id, starts_at, ends_at, owner_id)
                 VALUES (?, ?, ?, ?, ?)
                 RETURNING id, student_id, group_id, starts_at, ends_at, series_id, status, reminded",
            )
            .bind(student_id)
            .bind(group_id)
            .bind(lesson.start)
            .bind(lesson.end)
            .bind(owner)
            .fetch_one(&mut *tx)
            .await?;
            added.push(lesson);
        }

        if added.len() > 1 {
            let series_id = added[0].id;
            let filter = people_filter(owner);
            for lesson in &mut added {
                let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                    "UPDATE lessons SET series_id = ? WHERE id = ? AND ({filter})"
                )))
                .bind(series_id)
                .bind(lesson.id);
                if let Some(owner) = owner {
                    query = query.bind(owner);
                }
                query.execute(&mut *tx).await?;
                lesson.series_id = Some(series_id);
            }
        }

        tx.commit().await?;
        Ok(Booking::Added(added))
    }

    /// Активные уроки этого кабинета, начинающиеся в `(from, to]`: уроки активных
    /// учеников и все групповые.
    pub async fn upcoming_lessons(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<UpcomingLesson>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, UpcomingLesson>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id AS lesson_id, l.starts_at,
                    COALESCE(s.name, '👥 ' || g.name) AS title,
                    (SELECT MIN(r.minutes_before) FROM reminders_sent r
                     WHERE r.lesson_id = l.id AND r.owner_id IS l.owner_id) AS sent_min,
                    COALESCE(s.stream_url, g.stream_url) AS stream_url,
                    COALESCE(s.board_url, g.board_url) AS board_url
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND (s.active = 1 OR l.group_id IS NOT NULL)
               AND (s.id IS NOT NULL OR g.id IS NOT NULL)
               AND ? < l.starts_at AND l.starts_at <= ?
               AND (l.{filter})
             ORDER BY l.starts_at"
        )))
        .bind(from)
        .bind(to);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let lessons = query.fetch_all(&self.pool).await?;
        Ok(lessons)
    }

    /// Активные уроки этого кабинета, начинающиеся в `[from, to)`, по времени начала.
    /// Уроки убранных из списка учеников тоже: они всё ещё занимают время.
    pub async fn lessons_between(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<LessonDetails>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, LessonDetails>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id, l.starts_at, l.ends_at, l.series_id, l.status,
                    l.student_id, l.group_id, COALESCE(s.name, '👥 ' || g.name) AS title,
                    COALESCE(s.stream_url, g.stream_url) AS stream_url,
                    COALESCE(s.board_url, g.board_url) AS board_url, l.attendance, l.homework_due
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND ? <= l.starts_at AND l.starts_at < ?
               AND (s.id IS NOT NULL OR g.id IS NOT NULL)
               AND (l.{filter})
             ORDER BY l.starts_at"
        )))
        .bind(from)
        .bind(to);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let lessons = query.fetch_all(&self.pool).await?;
        Ok(lessons)
    }

    /// Активные уроки этого кабинета для ученика и групп, где он участник, которые
    /// начинаются не раньше `from`, по времени начала.
    pub async fn student_lessons_from(
        &self,
        student_id: i64,
        from: DateTime<Utc>,
    ) -> Result<Vec<LessonDetails>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, LessonDetails>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id, l.starts_at, l.ends_at, l.series_id, l.status,
                    l.student_id, l.group_id, COALESCE(s.name, '👥 ' || g.name) AS title,
                    COALESCE(s.stream_url, g.stream_url) AS stream_url,
                    COALESCE(s.board_url, g.board_url) AS board_url, l.attendance, l.homework_due
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND ? <= l.starts_at
               AND (l.student_id = ?
                    OR l.group_id IN (SELECT m.group_id FROM group_members m
                                      WHERE m.student_id = ?
                                        AND m.owner_id IS l.owner_id
                                        AND EXISTS (SELECT 1 FROM students ms
                                                    WHERE ms.id = m.student_id
                                                      AND ms.owner_id IS l.owner_id)
                                        AND EXISTS (SELECT 1 FROM groups mg
                                                    WHERE mg.id = m.group_id
                                                      AND mg.owner_id IS l.owner_id)))
               AND (s.id IS NOT NULL OR g.id IS NOT NULL)
               AND (l.{filter})
             ORDER BY l.starts_at"
        )))
        .bind(from)
        .bind(student_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let lessons = query.fetch_all(&self.pool).await?;
        Ok(lessons)
    }

    /// Урок этого кабинета по id в любом статусе.
    pub async fn lesson(&self, id: i64) -> Result<Option<LessonDetails>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, LessonDetails>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id, l.starts_at, l.ends_at, l.series_id, l.status,
                    l.student_id, l.group_id, COALESCE(s.name, '👥 ' || g.name) AS title,
                    COALESCE(s.stream_url, g.stream_url) AS stream_url,
                    COALESCE(s.board_url, g.board_url) AS board_url, l.attendance, l.homework_due
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.id = ? AND (s.id IS NOT NULL OR g.id IS NOT NULL)
               AND (l.{filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let lesson = query.fetch_optional(&self.pool).await?;
        Ok(lesson)
    }

    /// Отменяет урок этого кабинета. `false`, если он уже отменён, его нет или он
    /// принадлежит другому кабинету.
    pub async fn cancel_lesson(&self, id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE lessons SET status = 'cancelled'
             WHERE id = ? AND status = 'active' AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Отметка репетитора о посещении: `None` снимает отметку.
    /// Меняет только активный урок этого кабинета; `false`, если урока нет, он
    /// отменён или принадлежит другому кабинету.
    /// Проверку «урок уже прошёл» делает сервис, не база.
    pub async fn set_attendance(&self, lesson_id: i64, mark: Option<Attendance>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE lessons SET attendance = ?
             WHERE id = ? AND status = 'active' AND ({filter})"
        )))
        .bind(mark)
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Отменяет активные уроки серии этого кабинета, начинающиеся не раньше `from`.
    /// Прошедшие уроки остаются как были. Возвращает начала отменённых уроков по
    /// порядку.
    pub async fn cancel_series(
        &self,
        series_id: i64,
        from: DateTime<Utc>,
    ) -> Result<Vec<DateTime<Utc>>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, DateTime<Utc>>(sqlx::AssertSqlSafe(format!(
            "UPDATE lessons SET status = 'cancelled'
             WHERE series_id = ? AND status = 'active' AND ? <= starts_at AND ({filter})
             RETURNING starts_at"
        )))
        .bind(series_id)
        .bind(from);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let mut starts = query.fetch_all(&self.pool).await?;
        // Порядок строк у RETURNING не гарантирован.
        starts.sort();
        Ok(starts)
    }

    /// Активные уроки серии этого кабинета, начинающиеся не раньше `from`, по времени
    /// начала.
    pub async fn series_lessons_from(
        &self,
        series_id: i64,
        from: DateTime<Utc>,
    ) -> Result<Vec<LessonDetails>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, LessonDetails>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id, l.starts_at, l.ends_at, l.series_id, l.status,
                    l.student_id, l.group_id, COALESCE(s.name, '👥 ' || g.name) AS title,
                    COALESCE(s.stream_url, g.stream_url) AS stream_url,
                    COALESCE(s.board_url, g.board_url) AS board_url, l.attendance, l.homework_due
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND l.series_id = ? AND ? <= l.starts_at
               AND (s.id IS NOT NULL OR g.id IS NOT NULL)
               AND (l.{filter})
             ORDER BY l.starts_at"
        )))
        .bind(series_id)
        .bind(from);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let lessons = query.fetch_all(&self.pool).await?;
        Ok(lessons)
    }

    /// Переносит уроки, если их новое время свободно, и меняет `series_id` урокам
    /// из `regroup`: `None` выводит урок из серии, `Some` возвращает в серию.
    ///
    /// Как и в `add_lessons`, проверка и запись идут в одной транзакции. Переносимые уроки
    /// себе не мешают, а вот уроки, которые есть только в `regroup`, остаются на месте
    /// и время занимают.
    ///
    /// Защита от двойного нажатия — оптимистическая блокировка: урок обновляется,
    /// только если он всё ещё активен и начинается в `from`. Повторное нажатие
    /// не найдёт урок на старом месте и получит `Stale`, а не сдвинет серию второй раз.
    pub async fn move_lessons(
        &self,
        moves: &[LessonMove],
        regroup: &[(i64, Option<i64>)],
    ) -> Result<Moving> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let moving: HashSet<i64> = moves.iter().map(|m| m.lesson_id).collect();
        let mut conflicts = Vec::new();
        for m in moves {
            let mut busy = busy_lessons(&mut *tx, m.to.start, m.to.end, owner).await?;
            busy.retain(|b| !moving.contains(&b.lesson_id));
            if !busy.is_empty() {
                conflicts.push(m.to);
            }
        }
        if !conflicts.is_empty() {
            return Ok(Moving::Conflicts(conflicts));
        }

        for m in moves {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE lessons SET starts_at = ?, ends_at = ?
                 WHERE id = ? AND starts_at = ? AND status = 'active' AND ({filter})"
            )))
            .bind(m.to.start)
            .bind(m.to.end)
            .bind(m.lesson_id)
            .bind(m.from);
            if let Some(owner) = owner {
                query = query.bind(owner);
            }
            let updated = query.execute(&mut *tx).await?;
            if updated.rows_affected() == 0 {
                // Без commit: уже перенесённые в этой транзакции уроки откатятся.
                return Ok(Moving::Stale);
            }
            // Отправленные напоминания относились к старому времени. Без отметок урок
            // напомнится заново, как только что записанный: перенесённый за 20 минут
            // до начала получит одно «за 30», а не все пропущенные.
            let mut delete = sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM reminders_sent WHERE lesson_id = ? AND ({filter})"
            )))
            .bind(m.lesson_id);
            if let Some(owner) = owner {
                delete = delete.bind(owner);
            }
            delete.execute(&mut *tx).await?;
        }
        for &(lesson_id, series_id) in regroup {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE lessons SET series_id = ? WHERE id = ? AND ({filter})"
            )))
            .bind(series_id)
            .bind(lesson_id);
            if let Some(owner) = owner {
                query = query.bind(owner);
            }
            let updated = query.execute(&mut *tx).await?;
            if updated.rows_affected() == 0 {
                // Строка `regroup` чужого кабинета или уже изменилась: весь перенос
                // откатывается, чтобы серия не осталась наполовину перестроенной.
                return Ok(Moving::Stale);
            }
        }

        tx.commit().await?;
        Ok(Moving::Moved)
    }

    /// Меняет только концы уроков, если новое время свободно. Как и в `move_lessons`,
    /// проверка и запись идут в одной транзакции; правимые уроки себе не мешают.
    ///
    /// Защита от двойного нажатия — оптимистическая блокировка по обоим старым
    /// временам: урок обновляется, только если он всё ещё активен, начинается в
    /// `starts_at` и заканчивается в `old_end`. Повторное нажатие или уже изменённый
    /// урок получит `Stale`, и ничего не записано.
    ///
    /// Начало, серия и отметки напоминаний не трогаются: напоминания привязаны к
    /// началу, а урок остаётся в своей серии даже при правке по одному.
    pub async fn set_lesson_ends(&self, ends: &[LessonEnd]) -> Result<Moving> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

        let editing: HashSet<i64> = ends.iter().map(|e| e.lesson_id).collect();
        let mut conflicts = Vec::new();
        for e in ends {
            let mut busy = busy_lessons(&mut *tx, e.starts_at, e.new_end, owner).await?;
            busy.retain(|b| !editing.contains(&b.lesson_id));
            if !busy.is_empty() {
                conflicts.push(Interval::new(e.starts_at, e.new_end));
            }
        }
        if !conflicts.is_empty() {
            // Выходим без commit: Drop у `tx` откатит транзакцию сам.
            return Ok(Moving::Conflicts(conflicts));
        }

        for e in ends {
            let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE lessons SET ends_at = ?
                 WHERE id = ? AND starts_at = ? AND ends_at = ? AND status = 'active'
                   AND ({filter})"
            )))
            .bind(e.new_end)
            .bind(e.lesson_id)
            .bind(e.starts_at)
            .bind(e.old_end);
            if let Some(owner) = owner {
                query = query.bind(owner);
            }
            let updated = query.execute(&mut *tx).await?;
            if updated.rows_affected() == 0 {
                // Без commit: уже изменённые в этой транзакции уроки откатятся.
                return Ok(Moving::Stale);
            }
        }

        tx.commit().await?;
        Ok(Moving::Moved)
    }

    /// Отмечает, что напоминание за `minutes_before` минут об уроке этого кабинета
    /// отправлено. Повторная отметка ничего не меняет. `true`, если отметка этого
    /// кабинета записана сейчас; `false` — уже была, в том числе чужая строка с тем
    /// же глобальным ключом. Чужой урок — ошибка, отметки нет.
    pub async fn mark_reminded(&self, lesson_id: i64, minutes_before: u64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let query = sqlx::query(
            "INSERT OR IGNORE INTO reminders_sent (lesson_id, minutes_before, owner_id)
             VALUES (?, ?, ?)",
        )
        .bind(lesson_id)
        .bind(minutes_before as i64)
        .bind(owner);
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Отмечает, что сводка за `day` отправлена этим кабинетом. `false`, если
    /// уже была отмечена (своя строка; чужой день не помечает).
    pub async fn mark_digest(&self, day: NaiveDate) -> Result<bool> {
        let owner = self.people_owner().await?;
        let result = sqlx::query("INSERT OR IGNORE INTO digests_sent (owner_id, day) VALUES (?, ?)")
            .bind(owner)
            .bind(day)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Отмечает, что новости версии `id` разосланы этим кабинетом. `false`,
    /// если уже были отмечены (своя строка; чужой выпуск не помечает).
    pub async fn mark_release(&self, id: &str) -> Result<bool> {
        let owner = self.people_owner().await?;
        let result = sqlx::query("INSERT OR IGNORE INTO releases_sent (owner_id, id) VALUES (?, ?)")
            .bind(owner)
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Прикрепляет материал, задание или работу к уроку этого кабинета.
    /// Чужой урок (а для работы и чужой ученик) выглядит как отсутствующий:
    /// строка не создаётся, ошибка `урок вне кабинета` / `ученик вне кабинета`.
    pub async fn add_incoming_attachment(
        &self,
        target: AttachmentTarget,
        lesson_id: i64,
        attachment: IncomingAttachment<'_>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        if let AttachmentTarget::Work(student_id) = &target {
            let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT 1 FROM students WHERE id = ? AND ({filter})"
            )))
            .bind(*student_id);
            if let Some(owner) = owner {
                guard = guard.bind(owner);
            }
            if guard.fetch_optional(&self.pool).await?.is_none() {
                bail!("ученик вне кабинета: {student_id}");
            }
        }
        let query = match target {
            AttachmentTarget::Materials => sqlx::query(
                "INSERT INTO materials (lesson_id, kind, file_id, text, filename, size, created_at, owner_id)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(lesson_id),
            AttachmentTarget::Homework => sqlx::query(
                "INSERT INTO homework (lesson_id, kind, file_id, text, filename, size, created_at, owner_id)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(lesson_id),
            AttachmentTarget::Work(student_id) => sqlx::query(
                "INSERT INTO homework_works
                 (lesson_id, student_id, kind, file_id, text, filename, size, created_at, owner_id)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(lesson_id)
            .bind(student_id),
        };
        query
            .bind(attachment.kind)
            .bind(attachment.file_id)
            .bind(attachment.text)
            .bind(attachment.filename)
            .bind(attachment.size)
            .bind(now)
            .bind(owner)
            .execute(&self.pool)
            .await?;
        match target {
            AttachmentTarget::Materials => self.material_count(lesson_id).await,
            AttachmentTarget::Homework => self.homework_count(lesson_id).await,
            AttachmentTarget::Work(student_id) => {
                self.student_work_count(lesson_id, student_id).await
            }
        }
    }

    /// Запоминает размер файла, который не удалось отправить: только у строки
    /// этого кабинета. Чужая строка не меняется.
    pub async fn mark_oversized_attachment(
        &self,
        source: AttachmentSource,
        id: i64,
        file_id: &str,
        size: i64,
    ) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let query = format!(
            "UPDATE {} SET size = ? WHERE id = ? AND file_id = ? AND ({filter})",
            source.table()
        );
        // Имя таблицы выбирается из закрытого списка AttachmentSource.
        let mut query = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(size)
            .bind(id)
            .bind(file_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// Прикрепляет материал к уроку. `size` — размер файла из Telegram, если он
    /// известен; у текста и старых строк он остаётся NULL. Возвращает, сколько
    /// материалов у урока теперь.
    pub async fn add_material(
        &self,
        lesson_id: i64,
        kind: MaterialKind,
        file_id: Option<&str>,
        size: Option<i64>,
        text: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        self.add_incoming_attachment(
            AttachmentTarget::Materials,
            lesson_id,
            IncomingAttachment {
                kind,
                file_id,
                text,
                filename: None,
                size,
            },
            now,
        )
        .await
    }

    /// Все материалы урока этого кабинета в порядке добавления; чужой урок
    /// выглядит пустым.
    pub async fn materials(&self, lesson_id: i64) -> Result<Vec<Material>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Material>(sqlx::AssertSqlSafe(format!(
            "SELECT id, kind, file_id, text, path, filename, mime, size FROM materials
             WHERE lesson_id = ? AND ({filter}) ORDER BY id"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let materials = query.fetch_all(&self.pool).await?;
        Ok(materials)
    }

    /// Материалы урока этого кабинета, которые ещё не уходили с напоминанием.
    pub async fn unsent_materials(&self, lesson_id: i64) -> Result<Vec<Material>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Material>(sqlx::AssertSqlSafe(format!(
            "SELECT id, kind, file_id, text, path, filename, mime, size FROM materials
             WHERE lesson_id = ? AND sent = 0 AND ({filter}) ORDER BY id"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let materials = query.fetch_all(&self.pool).await?;
        Ok(materials)
    }

    /// Отмечает отправленными материалы урока этого кабинета с id не больше
    /// `last_id`: добавленные после выборки останутся неотправленными и уйдут со
    /// следующим напоминанием.
    pub async fn mark_materials_sent(&self, lesson_id: i64, last_id: i64) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE materials SET sent = 1 WHERE lesson_id = ? AND id <= ? AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(last_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// Удаляет все материалы урока этого кабинета. Возвращает, сколько удалено.
    pub async fn clear_materials(&self, lesson_id: i64) -> Result<u64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM materials WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected())
    }

    /// Сколько материалов у урока этого кабинета.
    pub async fn material_count(&self, lesson_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM materials WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Прикрепляет задание к уроку. Возвращает, сколько заданий у урока теперь.
    pub async fn add_homework(
        &self,
        lesson_id: i64,
        kind: MaterialKind,
        file_id: Option<&str>,
        text: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        self.add_incoming_attachment(
            AttachmentTarget::Homework,
            lesson_id,
            IncomingAttachment {
                kind,
                file_id,
                text,
                filename: None,
                size: None,
            },
            now,
        )
        .await
    }

    /// Записывает задание на доске из живого черновика репетитора этого кабинета
    /// и удаляет этот черновик одной транзакцией. Черновик удаляется только при
    /// совпадении кабинета, пользователя, урока, вида и срока, а урок должен
    /// принадлежать кабинету; без такого совпадения задание не пишется и
    /// возвращается `false` — повторное сообщение не добавит второе задание.
    pub async fn add_homework_from_draft(
        &self,
        user_id: i64,
        lesson_id: i64,
        draft_kind: DraftKind,
        text: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut consumed = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM material_drafts
             WHERE user_id = ? AND lesson_id = ? AND kind = ? AND expires_at > ?
               AND ({filter})
               AND EXISTS (SELECT 1 FROM lessons l2 WHERE l2.id = ? AND (l2.{filter}))"
        )))
        .bind(user_id)
        .bind(lesson_id)
        .bind(draft_kind)
        .bind(now);
        if let Some(owner) = owner {
            consumed = consumed.bind(owner);
        }
        consumed = consumed.bind(lesson_id);
        if let Some(owner) = owner {
            consumed = consumed.bind(owner);
        }
        let consumed = consumed.execute(&mut *tx).await?;
        if consumed.rows_affected() == 0 {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO homework (lesson_id, kind, file_id, text, created_at, owner_id)
             VALUES (?, ?, NULL, ?, ?, ?)",
        )
        .bind(lesson_id)
        .bind(MaterialKind::Board)
        .bind(text)
        .bind(now)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Все задания урока этого кабинета в порядке добавления; чужой урок
    /// выглядит пустым.
    pub async fn homework(&self, lesson_id: i64) -> Result<Vec<Material>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Material>(sqlx::AssertSqlSafe(format!(
            "SELECT id, kind, file_id, text, path, filename, mime, size FROM homework
             WHERE lesson_id = ? AND ({filter}) ORDER BY id"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let homework = query.fetch_all(&self.pool).await?;
        Ok(homework)
    }

    /// Сколько заданий у урока этого кабинета.
    pub async fn homework_count(&self, lesson_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM homework WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Сколько у урока этого кабинета заданий на доске.
    pub async fn board_homework_count(&self, lesson_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM homework WHERE lesson_id = ? AND kind = 'board' AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Удаляет все задания урока этого кабинета, сбрасывает срок ДЗ и отметки
    /// напоминаний/просрочки. Чужой урок не меняется. Возвращает, сколько заданий
    /// удалено.
    pub async fn clear_homework(&self, lesson_id: i64) -> Result<u64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut delete = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            delete = delete.bind(owner);
        }
        let result = delete.execute(&mut *tx).await?;
        let mut due = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE lessons SET homework_due = NULL WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            due = due.bind(owner);
        }
        due.execute(&mut *tx).await?;
        let mut reminders = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework_reminders_sent WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            reminders = reminders.bind(owner);
        }
        reminders.execute(&mut *tx).await?;
        let mut overdue = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework_overdue_sent WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            overdue = overdue.bind(owner);
        }
        overdue.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected())
    }

    /// Срок сдачи ДЗ урока этого кабинета (UTC); `None` убирает срок. Смена или
    /// снятие срока стирает отметки напоминаний и просрочки: уведомления должны
    /// сработать заново. Отмену урока проверяет сервис, не база. Чужой урок
    /// не меняется; `false`, если урока нет в этом кабинете.
    pub async fn set_homework_due(&self, lesson_id: i64, due: Option<DateTime<Utc>>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let mut update = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE lessons SET homework_due = ? WHERE id = ? AND ({filter})"
        )))
        .bind(due)
        .bind(lesson_id);
        if let Some(owner) = owner {
            update = update.bind(owner);
        }
        let result = update.execute(&mut *tx).await?;
        let mut reminders = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework_reminders_sent WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            reminders = reminders.bind(owner);
        }
        reminders.execute(&mut *tx).await?;
        let mut overdue = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework_overdue_sent WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            overdue = overdue.bind(owner);
        }
        overdue.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    /// Факт сдачи ДЗ: нажатие «Готово». Повторное нажатие обновляет время сдачи.
    /// Чужой урок или ученик выглядит как отсутствующий: ошибка `вне кабинета`,
    /// строка не пишется.
    pub async fn mark_submitted(&self, lesson_id: i64, student_id: i64, at: DateTime<Utc>) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM students WHERE id = ? AND ({filter})"
        )))
        .bind(student_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("ученик вне кабинета: {student_id}");
        }
        sqlx::query(
            "INSERT OR REPLACE INTO homework_submissions
             (lesson_id, student_id, submitted_at, owner_id)
             VALUES (?, ?, ?, ?)",
        )
        .bind(lesson_id)
        .bind(student_id)
        .bind(at)
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Факт сдачи без перезаписи: первая отметка побеждает. Вставка одна и та же
    /// проверяет, что урок не отменён, у него есть задание на доске и ученик —
    /// получатель урока, поэтому между проверкой и записью нет окна. Чужой урок
    /// или ученик — ошибка `вне кабинета`, строка не пишется. `true`, если строка
    /// записана сейчас, `false` — сдача уже была или условия не выполнены. Строка
    /// того же глобального ключа у другого владельца — ошибка конфликта.
    pub async fn mark_submitted_once(
        &self,
        lesson_id: i64,
        student_id: i64,
        at: DateTime<Utc>,
    ) -> Result<bool> {
        self.insert_submission_once(lesson_id, student_id, at, true)
            .await
    }

    /// Как `mark_submitted_once`, но для сдачи работой (файлом или текстом):
    /// задание на доске не требуется. Первая отметка побеждает, повторное «Готово»
    /// не перезаписывает время и не даёт повода слать уведомление ещё раз.
    pub async fn mark_work_submitted_once(
        &self,
        lesson_id: i64,
        student_id: i64,
        at: DateTime<Utc>,
    ) -> Result<bool> {
        self.insert_submission_once(lesson_id, student_id, at, false)
            .await
    }

    async fn insert_submission_once(
        &self,
        lesson_id: i64,
        student_id: i64,
        at: DateTime<Utc>,
        require_board: bool,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM students WHERE id = ? AND ({filter})"
        )))
        .bind(student_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("ученик вне кабинета: {student_id}");
        }
        // Условия владельца — в самой вставке: урок, задание и получатель
        // проверяются тем же снимком, что и запись, и чужой id в связке не
        // открывает сдачу. `NOT EXISTS` остаётся без области: пара (урок,
        // ученик) — глобальный ключ строки сдачи. То же условие сдачи ниже
        // проверяет, что нулевая вставка — конфликт ключа, а не обычный отказ.
        let board = if require_board {
            format!(
                "AND EXISTS (
                     SELECT 1 FROM homework
                     WHERE lesson_id = ? AND kind = 'board' AND ({filter})
                 )"
            )
        } else {
            String::new()
        };
        let eligible = format!(
            "EXISTS (
                 SELECT 1 FROM lessons
                 WHERE id = ? AND status <> 'cancelled' AND ({filter})
             )
             {board}
             AND EXISTS (
                 SELECT 1
                 FROM lessons l
                 JOIN students s
                   ON s.id = l.student_id
                   OR s.id IN (
                       SELECT m.student_id FROM group_members m
                       WHERE m.group_id = l.group_id AND m.owner_id IS l.owner_id
                         AND EXISTS (SELECT 1 FROM students ms
                                     WHERE ms.id = m.student_id
                                       AND ms.owner_id IS l.owner_id)
                         AND EXISTS (SELECT 1 FROM groups mg
                                     WHERE mg.id = m.group_id
                                       AND mg.owner_id IS l.owner_id)
                   )
                 WHERE l.id = ? AND s.id = ? AND s.active = 1
                   AND (l.{filter}) AND (s.{filter})
             )"
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at, owner_id)
             SELECT ?, ?, ?, ?
             WHERE NOT EXISTS (
                 SELECT 1 FROM homework_submissions WHERE lesson_id = ? AND student_id = ?
             )
             AND {eligible}"
        )))
        .bind(lesson_id)
        .bind(student_id)
        .bind(at)
        .bind(owner)
        .bind(lesson_id)
        .bind(student_id)
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        if require_board {
            query = query.bind(lesson_id);
            if let Some(owner) = owner {
                query = query.bind(owner);
            }
        }
        query = query.bind(lesson_id).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let result = query.execute(&mut *tx).await?;
        if result.rows_affected() == 0 {
            // Строка с глобальным ключом (урок, ученик) могла остаться от прежнего
            // владельца. Но только когда сдача иначе проходит: отменённый урок,
            // урок без доски (для этой проверки) и не-получатель — обычный
            // `false`, не конфликт.
            let mut existing = sqlx::query_scalar::<_, Option<i64>>(sqlx::AssertSqlSafe(format!(
                "SELECT hs.owner_id FROM homework_submissions hs
                 WHERE hs.lesson_id = ? AND hs.student_id = ? AND {eligible}"
            )))
            .bind(lesson_id)
            .bind(student_id)
            .bind(lesson_id);
            if let Some(owner) = owner {
                existing = existing.bind(owner);
            }
            if require_board {
                existing = existing.bind(lesson_id);
                if let Some(owner) = owner {
                    existing = existing.bind(owner);
                }
            }
            existing = existing.bind(lesson_id).bind(student_id);
            if let Some(owner) = owner {
                existing = existing.bind(owner).bind(owner);
            }
            let existing: Option<Option<i64>> = existing.fetch_optional(&mut *tx).await?;
            if existing.is_some_and(|existing| existing != owner) {
                bail!(
                    "сдача принадлежит другому кабинету: урок {lesson_id}, ученик {student_id}"
                );
            }
        }
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    /// Убирает факт сдачи этого кабинета: ученик сдаёт заново после очистки его работ.
    pub async fn clear_submission(&self, lesson_id: i64, student_id: i64) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework_submissions
             WHERE lesson_id = ? AND student_id = ? AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// Время сдачи ДЗ учеником этого кабинета; `None`, если сдачи не было.
    pub async fn submission(&self, lesson_id: i64, student_id: i64) -> Result<Option<DateTime<Utc>>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, DateTime<Utc>>(sqlx::AssertSqlSafe(format!(
            "SELECT submitted_at FROM homework_submissions
             WHERE lesson_id = ? AND student_id = ? AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let at = query.fetch_optional(&self.pool).await?;
        Ok(at)
    }

    /// Кто из активных получателей урока этого кабинета сдал ДЗ: строка на ученика,
    /// `submitted_at` — `None`, пока не сдал. Чужой урок выглядит пустым. Порядок
    /// как у `works`: по имени, затем по id.
    pub async fn homework_status(&self, lesson_id: i64) -> Result<Vec<HomeworkStudentStatus>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, HomeworkStudentStatus>(sqlx::AssertSqlSafe(format!(
            "SELECT s.id AS student_id, s.user_id, s.name, hs.submitted_at
             FROM lessons l
             JOIN students s
               ON s.id = l.student_id
               OR s.id IN (SELECT m.student_id FROM group_members m
                           WHERE m.group_id = l.group_id AND m.owner_id IS l.owner_id
                             AND EXISTS (SELECT 1 FROM students ms
                                         WHERE ms.id = m.student_id
                                           AND ms.owner_id IS l.owner_id)
                             AND EXISTS (SELECT 1 FROM groups mg
                                         WHERE mg.id = m.group_id
                                           AND mg.owner_id IS l.owner_id))
             LEFT JOIN homework_submissions hs
               ON hs.lesson_id = l.id AND hs.student_id = s.id
               AND hs.owner_id IS l.owner_id
             WHERE l.id = ? AND s.active = 1 AND (l.{filter}) AND (s.{filter})
             ORDER BY s.name, s.id"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Уроки и ученики этого кабинета, которым, возможно, пора напомнить о ДЗ:
    /// активные уроки со сроком не позже `now + max_hours` (включая просроченные),
    /// с заданием и без сдачи этого ученика. Учеников без Telegram (user_id < 0)
    /// не отсеивает: это делает notify::send.
    pub async fn homework_reminders_due(
        &self,
        now: DateTime<Utc>,
        max_hours: u64,
    ) -> Result<Vec<HomeworkReminder>> {
        let hours = i64::try_from(max_hours)
            .map_err(|_| anyhow!("HOMEWORK_REMINDER_HOURS не помещается в длительность: {max_hours}"))?;
        let window = TimeDelta::try_hours(hours)
            .ok_or_else(|| anyhow!("HOMEWORK_REMINDER_HOURS слишком велик: {max_hours}"))?;
        let until = now.checked_add_signed(window).ok_or_else(|| {
            anyhow!("окно HOMEWORK_REMINDER_HOURS выходит за допустимое время: {max_hours}")
        })?;
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, HomeworkReminder>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id AS lesson_id, s.id AS student_id, s.user_id,
                    COALESCE(ls.name, '👥 ' || g.name) AS title,
                    l.starts_at, l.homework_due AS due,
                    (SELECT MIN(r.hours_before) FROM homework_reminders_sent r
                     WHERE r.lesson_id = l.id AND r.student_id = s.id
                       AND r.owner_id IS l.owner_id) AS sent_hours
             FROM lessons l
             JOIN students s
               ON s.id = l.student_id
               OR s.id IN (SELECT m.student_id FROM group_members m
                           WHERE m.group_id = l.group_id AND m.owner_id IS l.owner_id)
             LEFT JOIN students ls ON ls.id = l.student_id AND ls.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND s.active = 1
               AND (ls.id IS NOT NULL OR g.id IS NOT NULL)
               AND l.homework_due IS NOT NULL AND l.homework_due <= ?
               AND EXISTS (SELECT 1 FROM homework h
                           WHERE h.lesson_id = l.id AND h.owner_id IS l.owner_id)
               AND NOT EXISTS (SELECT 1 FROM homework_submissions hs
                               WHERE hs.lesson_id = l.id AND hs.student_id = s.id
                                 AND hs.owner_id IS l.owner_id)
               AND (l.{filter}) AND (s.{filter})
             ORDER BY l.homework_due, l.id, s.name, s.id"
        )))
        .bind(until);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Отмечает, что напоминание за `hours_before` часов о ДЗ этого кабинета
    /// отправлено. Повторная отметка ничего не меняет. `true`, если отметка этого
    /// кабинета записана сейчас; `false` — уже была, в том числе чужая строка с тем
    /// же глобальным ключом. Чужой урок или ученик — ошибка `вне кабинета`,
    /// отметки нет.
    pub async fn mark_homework_reminded(&self, lesson_id: i64, student_id: i64, hours_before: u64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM students WHERE id = ? AND ({filter})"
        )))
        .bind(student_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("ученик вне кабинета: {student_id}");
        }
        let result = sqlx::query(
            "INSERT OR IGNORE INTO homework_reminders_sent
             (lesson_id, student_id, hours_before, owner_id)
             VALUES (?, ?, ?, ?)",
        )
        .bind(lesson_id)
        .bind(student_id)
        .bind(hours_before as i64)
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Уроки этого кабинета с истёкшим сроком ДЗ для уведомления репетитора:
    /// активные, с заданием, без отметки об отправке. `not_submitted` — число
    /// активных получателей без сдачи; 0 тоже возвращается, чтобы задача могла
    /// молча поставить отметку.
    pub async fn homework_overdue_due(&self, now: DateTime<Utc>) -> Result<Vec<HomeworkOverdue>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        // Фильтр ученика стоит в подзапросе `SELECT`, поэтому его владелец
        // привязывается раньше `now`, а владелец урока — последним.
        let mut query = sqlx::query_as::<_, HomeworkOverdue>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id AS lesson_id,
                    COALESCE(ls.name, '👥 ' || g.name) AS title,
                    l.starts_at, l.homework_due AS due,
                    (SELECT COUNT(*) FROM students s
                     WHERE (s.id = l.student_id
                            OR s.id IN (SELECT m.student_id FROM group_members m
                                        WHERE m.group_id = l.group_id
                                          AND m.owner_id IS l.owner_id))
                       AND s.active = 1 AND (s.{filter})
                       AND NOT EXISTS (SELECT 1 FROM homework_submissions hs
                                       WHERE hs.lesson_id = l.id AND hs.student_id = s.id
                                         AND hs.owner_id IS l.owner_id)
                    ) AS not_submitted
             FROM lessons l
             LEFT JOIN students ls ON ls.id = l.student_id AND ls.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active'
               AND (ls.id IS NOT NULL OR g.id IS NOT NULL)
               AND l.homework_due IS NOT NULL AND l.homework_due <= ?
               AND EXISTS (SELECT 1 FROM homework h
                           WHERE h.lesson_id = l.id AND h.owner_id IS l.owner_id)
               AND NOT EXISTS (SELECT 1 FROM homework_overdue_sent o
                               WHERE o.lesson_id = l.id AND o.owner_id IS l.owner_id)
               AND (l.{filter})
             ORDER BY l.homework_due, l.id"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query = query.bind(now);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Отмечает, что уведомление о просрочке ДЗ урока этого кабинета отправлено.
    /// Чужой урок — ошибка `вне кабинета`, отметки нет. `false`, если уже было
    /// отмечено.
    pub async fn mark_homework_overdue(&self, lesson_id: i64, at: DateTime<Utc>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let result = sqlx::query(
            "INSERT OR IGNORE INTO homework_overdue_sent (lesson_id, sent_at, owner_id)
             VALUES (?, ?, ?)",
        )
        .bind(lesson_id)
        .bind(at)
        .bind(owner)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Неотменённые уроки этого кабинета с ДЗ для обзора репетитора: по сроку
    /// (без срока — в конце), затем по началу, не больше `limit`.
    pub async fn homework_lessons(&self, limit: u32) -> Result<Vec<HomeworkLesson>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, HomeworkLesson>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id AS lesson_id, COALESCE(ls.name, '👥 ' || g.name) AS title,
                    l.starts_at, l.homework_due AS due
             FROM lessons l
             LEFT JOIN students ls ON ls.id = l.student_id AND ls.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status != 'cancelled'
               AND (ls.id IS NOT NULL OR g.id IS NOT NULL)
               AND EXISTS (SELECT 1 FROM homework h
                           WHERE h.lesson_id = l.id AND h.owner_id IS l.owner_id)
               AND (l.{filter})
             ORDER BY (l.homework_due IS NULL), l.homework_due, l.starts_at
             LIMIT ?"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.bind(limit as i64).fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Неотменённые уроки этого кабинета с ДЗ, срок которых попадает в `[from, to)`
    /// или уже прошёл (`homework_due < now`): блок «ДЗ» ежедневной сводки. По сроку,
    /// затем по началу.
    pub async fn homework_due_between(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<Vec<HomeworkLesson>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, HomeworkLesson>(sqlx::AssertSqlSafe(format!(
            "SELECT l.id AS lesson_id, COALESCE(ls.name, '👥 ' || g.name) AS title,
                    l.starts_at, l.homework_due AS due
             FROM lessons l
             LEFT JOIN students ls ON ls.id = l.student_id AND ls.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status != 'cancelled'
               AND (ls.id IS NOT NULL OR g.id IS NOT NULL)
               AND EXISTS (SELECT 1 FROM homework h
                           WHERE h.lesson_id = l.id AND h.owner_id IS l.owner_id)
               AND ((l.homework_due >= ? AND l.homework_due < ?) OR l.homework_due < ?)
               AND (l.{filter})
             ORDER BY l.homework_due, l.starts_at"
        )))
        .bind(from)
        .bind(to)
        .bind(now);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Прикрепляет работу ученика. Возвращает, сколько работ этого ученика у урока теперь.
    pub async fn add_work(
        &self,
        lesson_id: i64,
        student_id: i64,
        kind: MaterialKind,
        file_id: Option<&str>,
        text: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        self.add_incoming_attachment(
            AttachmentTarget::Work(student_id),
            lesson_id,
            IncomingAttachment {
                kind,
                file_id,
                text,
                filename: None,
                size: None,
            },
            now,
        )
        .await
    }

    /// Прикрепляет материал, загруженный из браузера: файл на диске, не в Telegram.
    /// Урок этого кабинета обязателен; чужой выглядит как отсутствующий.
    /// Возвращает id новой строки.
    pub async fn add_material_file(
        &self,
        lesson_id: i64,
        kind: MaterialKind,
        filename: &str,
        mime: &str,
        size: i64,
        path: &str,
        text: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO materials (lesson_id, kind, file_id, text, created_at, path, filename, mime, size, owner_id)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(lesson_id)
        .bind(kind)
        .bind(text)
        .bind(now)
        .bind(path)
        .bind(filename)
        .bind(mime)
        .bind(size)
        .bind(owner)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Заменяет Telegram-файл материала файлом с диска, сохраняя id строки.
    /// `text = None` оставляет прежнюю подпись. `false`, если строки нет, она
    /// уже не Telegram-файл или принадлежит другому кабинету: замена не должна
    /// затирать чужую запись.
    pub async fn replace_attachment(
        &self,
        source: AttachmentSource,
        id: i64,
        file_id: &str,
        replacement: ReplacementFile<'_>,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let query = format!(
            "UPDATE {}
             SET kind = ?, file_id = NULL, path = ?, filename = ?, mime = ?, size = ?,
                 text = COALESCE(?, text)
             WHERE id = ? AND file_id = ? AND path IS NULL AND ({filter})",
            source.table(),
        );
        // Имя таблицы выбирается из закрытого списка AttachmentSource.
        let mut query = sqlx::query(sqlx::AssertSqlSafe(query))
            .bind(replacement.kind)
            .bind(replacement.path)
            .bind(replacement.filename)
            .bind(replacement.mime)
            .bind(replacement.size)
            .bind(replacement.text)
            .bind(id)
            .bind(file_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Прикрепляет задание, загруженное из браузера. Урок этого кабинета
    /// обязателен; чужой выглядит как отсутствующий. Возвращает id новой строки.
    pub async fn add_homework_file(
        &self,
        lesson_id: i64,
        kind: MaterialKind,
        filename: &str,
        mime: &str,
        size: i64,
        path: &str,
        text: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO homework (lesson_id, kind, file_id, text, created_at, path, filename, mime, size, owner_id)
             VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(lesson_id)
        .bind(kind)
        .bind(text)
        .bind(now)
        .bind(path)
        .bind(filename)
        .bind(mime)
        .bind(size)
        .bind(owner)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Прикрепляет работу ученика, загруженную из браузера. Урок и ученик этого
    /// кабинета обязательны; чужие выглядят как отсутствующие.
    /// Возвращает id новой строки.
    pub async fn add_work_file(
        &self,
        lesson_id: i64,
        student_id: i64,
        kind: MaterialKind,
        filename: &str,
        mime: &str,
        size: i64,
        path: &str,
        text: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("урок вне кабинета: {lesson_id}");
        }
        let mut guard = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT 1 FROM students WHERE id = ? AND ({filter})"
        )))
        .bind(student_id);
        if let Some(owner) = owner {
            guard = guard.bind(owner);
        }
        if guard.fetch_optional(&self.pool).await?.is_none() {
            bail!("ученик вне кабинета: {student_id}");
        }
        let id = sqlx::query_scalar::<_, i64>(
            "INSERT INTO homework_works (lesson_id, student_id, kind, file_id, text, created_at, path, filename, mime, size, owner_id)
             VALUES (?, ?, ?, NULL, ?, ?, ?, ?, ?, ?, ?) RETURNING id",
        )
        .bind(lesson_id)
        .bind(student_id)
        .bind(kind)
        .bind(text)
        .bind(now)
        .bind(path)
        .bind(filename)
        .bind(mime)
        .bind(size)
        .bind(owner)
        .fetch_one(&self.pool)
        .await?;
        Ok(id)
    }

    /// Все работы урока этого кабинета с именем ученика: по имени ученика, затем
    /// в порядке добавления. Чужой урок и чужой ученик не видны.
    pub async fn works(&self, lesson_id: i64) -> Result<Vec<Work>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Work>(sqlx::AssertSqlSafe(format!(
            "SELECT w.id, w.kind, w.file_id, w.text, w.path, w.filename, w.mime, w.size,
                    s.name AS student_name, w.comment
             FROM homework_works w JOIN students s ON s.id = w.student_id
             WHERE w.lesson_id = ? AND (w.{filter}) AND (s.{filter}) ORDER BY s.name, w.id"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let works = query.fetch_all(&self.pool).await?;
        Ok(works)
    }

    /// Работы одного ученика к уроку в порядке добавления.
    pub async fn student_works(&self, lesson_id: i64, student_id: i64) -> Result<Vec<Material>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Material>(sqlx::AssertSqlSafe(format!(
            "SELECT id, kind, file_id, text, path, filename, mime, size FROM homework_works
             WHERE lesson_id = ? AND student_id = ? AND ({filter}) ORDER BY id"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let works = query.fetch_all(&self.pool).await?;
        Ok(works)
    }

    /// Комментарий репетитора к работе этого кабинета; `None` стирает. Текст
    /// хранится как передан: trim и «пустое → None» — на сервисе. `false`, если
    /// работы с таким id нет или она чужая.
    pub async fn set_work_comment(&self, work_id: i64, comment: Option<&str>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE homework_works SET comment = ? WHERE id = ? AND ({filter})"
        )))
        .bind(comment)
        .bind(work_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Id ученика, сдавшего работу; `None`, если работы нет или она чужая.
    /// Для проверки «чья работа».
    pub async fn work_student(&self, work_id: i64) -> Result<Option<i64>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT student_id FROM homework_works WHERE id = ? AND ({filter})"
        )))
        .bind(work_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let student_id = query.fetch_optional(&self.pool).await?;
        Ok(student_id)
    }

    /// Работы одного ученика к уроку с именем и комментарием, в порядке добавления.
    /// В отличие от `student_works` (материалы для отправки ботом) отдаёт полные `Work`.
    pub async fn student_work_details(&self, lesson_id: i64, student_id: i64) -> Result<Vec<Work>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Work>(sqlx::AssertSqlSafe(format!(
            "SELECT w.id, w.kind, w.file_id, w.text, w.path, w.filename, w.mime, w.size,
                    s.name AS student_name, w.comment
             FROM homework_works w JOIN students s ON s.id = w.student_id
             WHERE w.lesson_id = ? AND w.student_id = ?
               AND (w.{filter}) AND (s.{filter}) ORDER BY w.id"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let works = query.fetch_all(&self.pool).await?;
        Ok(works)
    }

    /// Всего работ у урока этого кабинета (все ученики).
    pub async fn work_count(&self, lesson_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM homework_works WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Работ одного ученика у урока этого кабинета.
    pub async fn student_work_count(&self, lesson_id: i64, student_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM homework_works WHERE lesson_id = ? AND student_id = ? AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Материал по id вместе с id его урока: для отдачи файла. Чужой id — `None`.
    pub async fn material_file(&self, id: i64) -> Result<Option<(i64, Material)>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT lesson_id, id, kind, file_id, text, path, filename, mime, size
             FROM materials WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let row = query.fetch_optional(&self.pool).await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some((row.try_get::<i64, _>("lesson_id")?, Material::from_row(&row)?)))
    }

    /// Задание по id вместе с id его урока: для отдачи файла. Чужой id — `None`.
    pub async fn homework_file(&self, id: i64) -> Result<Option<(i64, Material)>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT lesson_id, id, kind, file_id, text, path, filename, mime, size
             FROM homework WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let row = query.fetch_optional(&self.pool).await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some((row.try_get::<i64, _>("lesson_id")?, Material::from_row(&row)?)))
    }

    /// Работа по id вместе с id её ученика: для отдачи файла. Чужой id — `None`.
    pub async fn work_file(&self, id: i64) -> Result<Option<(i64, Material)>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT student_id, id, kind, file_id, text, path, filename, mime, size
             FROM homework_works WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let row = query.fetch_optional(&self.pool).await?;
        let Some(row) = row else { return Ok(None) };
        Ok(Some((row.try_get::<i64, _>("student_id")?, Material::from_row(&row)?)))
    }

    /// Имена файлов на диске у материалов этого кабинета: для удаления при очистке.
    pub async fn material_paths(&self, lesson_id: i64) -> Result<Vec<String>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
            "SELECT path FROM materials WHERE lesson_id = ? AND path IS NOT NULL AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let paths = query.fetch_all(&self.pool).await?;
        Ok(paths)
    }

    /// Имена файлов на диске у заданий этого кабинета: для удаления при очистке.
    pub async fn homework_paths(&self, lesson_id: i64) -> Result<Vec<String>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
            "SELECT path FROM homework WHERE lesson_id = ? AND path IS NOT NULL AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let paths = query.fetch_all(&self.pool).await?;
        Ok(paths)
    }

    /// Имена файлов на диске у работ одного ученика этого кабинета: для удаления
    /// при очистке.
    pub async fn student_work_paths(&self, lesson_id: i64, student_id: i64) -> Result<Vec<String>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(format!(
            "SELECT path FROM homework_works
             WHERE lesson_id = ? AND student_id = ? AND path IS NOT NULL AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let paths = query.fetch_all(&self.pool).await?;
        Ok(paths)
    }

    /// Удаляет работы одного ученика у урока этого кабинета. Возвращает, сколько
    /// удалено; чужой урок или ученик не трогает ничего.
    pub async fn clear_student_works(&self, lesson_id: i64, student_id: i64) -> Result<u64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM homework_works WHERE lesson_id = ? AND student_id = ? AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected())
    }

    /// Следующие сообщения пользователя до `expires_at` прикрепляются к уроку
    /// этого кабинета. Прежний черновик пользователя в нём заменяется; черновик
    /// того же пользователя в другом кабинете не виден. Урок вне кабинета —
    /// ошибка `черновик вне кабинета`.
    pub async fn start_draft(
        &self,
        user_id: i64,
        lesson_id: i64,
        kind: DraftKind,
        expires_at: DateTime<Utc>,
    ) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let sql = format!(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at, owner_id)
             SELECT ?, ?, ?, ?, ?
             WHERE EXISTS (SELECT 1 FROM lessons l2 WHERE l2.id = ? AND (l2.{filter}))
             ON CONFLICT DO UPDATE
             SET lesson_id = excluded.lesson_id, kind = excluded.kind,
                 expires_at = excluded.expires_at"
        );
        // Условие из закрытого `people_filter`; id и владелец — только `?`.
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .bind(lesson_id)
            .bind(kind)
            .bind(expires_at)
            .bind(owner)
            .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        if result.rows_affected() == 0 {
            bail!("черновик вне кабинета: урок {lesson_id}");
        }
        Ok(())
    }

    /// Урок и вид черновика пользователя в этом кабинете; `None`, если черновика
    /// нет или он истёк.
    pub async fn draft(
        &self,
        user_id: i64,
        now: DateTime<Utc>,
    ) -> Result<Option<(i64, DraftKind)>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT lesson_id, kind FROM material_drafts
             WHERE user_id = ? AND expires_at > ? AND ({filter})"
        )))
        .bind(user_id)
        .bind(now);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let draft = query.fetch_optional(&self.pool).await?;
        Ok(draft)
    }

    /// Сохраняет ссылку на трансляцию ученика или группы, `None` стирает её.
    /// Возвращает `false`, если такого ученика или группы нет или он чужой кабинету.
    pub async fn set_stream_url(&self, who: Who, url: Option<&str>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let (table, id) = board_table(who);
        let sql = format!("UPDATE {table} SET stream_url = ? WHERE id = ? AND ({filter})");
        // Имя таблицы — из закрытого `board_table`, остальное — литералы и `?`.
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(url).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Ссылка на трансляцию ученика или группы. `None` у чужой кабинету строки.
    pub async fn stream_url(&self, who: Who) -> Result<Option<String>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let (table, id) = board_table(who);
        let sql = format!("SELECT stream_url FROM {table} WHERE id = ? AND ({filter})");
        // Имя таблицы — из закрытого `board_table`, остальное — литералы и `?`.
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let url: Option<Option<String>> = query.fetch_optional(&self.pool).await?;
        Ok(url.flatten())
    }

    /// Сохраняет ссылку на доску ученика или группы этого кабинета, `None` стирает
    /// её. Возвращает `false`, если такого ученика или группы нет в этом кабинете.
    /// Строку без владельца видит только общий дескриптор базы без кабинетов.
    pub async fn set_board_url(&self, who: Who, url: Option<&str>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let (table, id) = board_table(who);
        let sql = format!("UPDATE {table} SET board_url = ? WHERE id = ? AND ({filter})");
        // Имя таблицы — из закрытого `board_table`, остальное — литералы и `?`.
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(url).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Ссылка на доску ученика или группы этого кабинета. `None` у чужой строки;
    /// строку без владельца видит только общий дескриптор базы без кабинетов.
    pub async fn board_url(&self, who: Who) -> Result<Option<String>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let (table, id) = board_table(who);
        let sql = format!("SELECT board_url FROM {table} WHERE id = ? AND ({filter})");
        // Имя таблицы — из закрытого `board_table`, остальное — литералы и `?`.
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let url: Option<Option<String>> = query.fetch_optional(&self.pool).await?;
        Ok(url.flatten())
    }

    /// Может ли текущий дескриптор читать и менять ссылку на доску этой строки:
    /// только строка своего кабинета. Строку без владельца видит только общий
    /// дескриптор базы без кабинетов.
    pub async fn can_manage_board(&self, who: Who) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let (table, id) = board_table(who);
        let sql = format!("SELECT id FROM {table} WHERE id = ? AND ({filter})");
        // Имя таблицы — из закрытого `board_table`, остальное — литералы и `?`.
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let found: Option<i64> = query.fetch_optional(&self.pool).await?;
        Ok(found.is_some())
    }

    /// Может ли текущий дескриптор открывать урок и сохранять его задания: только
    /// урок своего кабинета. Строку без владельца кабинет не угадывает; её видит
    /// только общий дескриптор базы без кабинетов.
    pub async fn can_manage_lesson(&self, lesson_id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT id FROM lessons WHERE id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let found: Option<i64> = query.fetch_optional(&self.pool).await?;
        Ok(found.is_some())
    }

    pub async fn end_draft(&self, user_id: i64) -> Result<()> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM material_drafts WHERE user_id = ? AND ({filter})"
        )))
        .bind(user_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// Удаляет живой черновик этого кабинета, только если он принадлежит этому
    /// уроку и виду; `true` — черновик закрыт сейчас. Старая кнопка не закрывает
    /// чужой черновик.
    pub async fn end_draft_if(
        &self,
        user_id: i64,
        lesson_id: i64,
        kind: DraftKind,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM material_drafts
             WHERE user_id = ? AND lesson_id = ? AND kind = ? AND expires_at > ?
               AND ({filter})"
        )))
        .bind(user_id)
        .bind(lesson_id)
        .bind(kind)
        .bind(now);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Находит группу по имени без учёта регистра или создаёт её. Имя обрезается по краям.
    /// Новая группа записывается за кабинетом дескриптора; существующая не меняет владельца.
    /// Поиск видит только группы этого кабинета: одинаковое имя у двух репетиторов —
    /// две строки, а не одна общая.
    pub async fn upsert_group(&self, name: &str) -> Result<Group> {
        let name = name.trim();
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        // Сравниваем в Rust: `NOCASE` в SQLite сворачивает только латиницу,
        // а `Питон` и `питон` должны быть одной группой.
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Group>(sqlx::AssertSqlSafe(format!(
            "SELECT id, name, lesson_minutes FROM groups WHERE ({filter})"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let existing = query.fetch_all(&mut *tx).await?;
        let lower = name.to_lowercase();
        if let Some(group) = existing
            .into_iter()
            .find(|g| g.name.to_lowercase() == lower)
        {
            return Ok(group);
        }
        let group = sqlx::query_as::<_, Group>(
            "INSERT INTO groups (name, owner_id) VALUES (?, ?)
             RETURNING id, name, lesson_minutes",
        )
        .bind(name)
        .bind(owner)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(group)
    }

    /// Группа кабинета дескриптора по id, если она есть.
    pub async fn group_by_id(&self, id: i64) -> Result<Option<Group>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Group>(sqlx::AssertSqlSafe(format!(
            "SELECT id, name, lesson_minutes FROM groups WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let group = query.fetch_optional(&self.pool).await?;
        Ok(group)
    }

    /// Все группы кабинета дескриптора по имени.
    pub async fn groups(&self) -> Result<Vec<Group>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Group>(sqlx::AssertSqlSafe(format!(
            "SELECT id, name, lesson_minutes FROM groups WHERE ({filter}) ORDER BY name"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let groups = query.fetch_all(&self.pool).await?;
        Ok(groups)
    }

    /// Длительность занятия в целых минутах; `None` стирает значение.
    /// Возвращает `false`, если группы с таким id нет в кабинете дескриптора.
    pub async fn set_group_lesson_minutes(&self, id: i64, minutes: Option<i64>) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE groups SET lesson_minutes = ? WHERE id = ? AND ({filter})"
        )))
        .bind(minutes)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// `students.id` участников группы кабинета дескриптора, активных и нет, по возрастанию.
    pub async fn group_member_ids(&self, group_id: i64) -> Result<Vec<i64>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT m.student_id FROM group_members m JOIN groups g ON g.id = m.group_id
             WHERE m.group_id = ? AND (m.{filter}) AND (g.{filter})
             ORDER BY m.student_id"
        )))
        .bind(group_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let ids = query.fetch_all(&self.pool).await?;
        Ok(ids)
    }

    /// Добавляет ученика в группу или убирает из неё. `true`, если после вызова он участник.
    /// Обе стороны должны принадлежать кабинету дескриптора: чужую группу или
    /// чужого ученика связка не трогает и не создаёт.
    pub async fn toggle_member(&self, group_id: i64, student_id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let filter = people_filter(owner);
        let mut delete = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM group_members
             WHERE group_id = ? AND student_id = ? AND (group_members.{filter})"
        )))
        .bind(group_id)
        .bind(student_id);
        if let Some(owner) = owner {
            delete = delete.bind(owner);
        }
        let removed = delete.execute(&mut *tx).await?.rows_affected();
        if removed > 0 {
            tx.commit().await?;
            return Ok(false);
        }
        // Связка пишется только из строк этого кабинета: чужой id не проходит
        // фильтр, и вставка не находит строки.
        let mut insert = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO group_members (group_id, student_id, owner_id)
             SELECT g.id, s.id, ? FROM groups g, students s
             WHERE g.id = ? AND s.id = ? AND (g.{filter}) AND (s.{filter})
             ON CONFLICT DO NOTHING"
        )))
        .bind(owner)
        .bind(group_id)
        .bind(student_id);
        if let Some(owner) = owner {
            insert = insert.bind(owner).bind(owner);
        }
        let inserted = insert.execute(&mut *tx).await?.rows_affected();
        if inserted == 0 {
            bail!(
                "связка вне кабинета: группа {group_id} или ученик {student_id} \
                 не принадлежит кабинету"
            );
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Telegram id активных учеников этого кабинета, которым адресован урок: его ученик
    /// или участники его группы по имени. Статус урока не смотрим: уведомление об
    /// отмене уходит уже после отмены. Нет урока или он чужой — пустой список.
    pub async fn lesson_recipients(&self, lesson_id: i64) -> Result<Vec<i64>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT s.user_id
             FROM lessons l
             JOIN students s
               ON s.id = l.student_id
               OR s.id IN (SELECT m.student_id FROM group_members m
                           WHERE m.group_id = l.group_id AND m.owner_id IS l.owner_id
                             AND EXISTS (SELECT 1 FROM students ms
                                         WHERE ms.id = m.student_id
                                           AND ms.owner_id IS l.owner_id)
                             AND EXISTS (SELECT 1 FROM groups mg
                                         WHERE mg.id = m.group_id
                                           AND mg.owner_id IS l.owner_id))
             WHERE l.id = ? AND s.active = 1 AND (s.{filter}) AND (l.{filter})
             ORDER BY s.name, s.id"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner).bind(owner);
        }
        let ids = query.fetch_all(&self.pool).await?;
        Ok(ids)
    }

    /// Создаёт тест в библиотеке этого кабинета.
    pub async fn create_test(
        &self,
        title: &str,
        json: &str,
        answers: &str,
        allow_retakes: bool,
        pausable: bool,
        now: DateTime<Utc>,
    ) -> Result<Test> {
        let owner = self.people_owner().await?;
        let test = sqlx::query_as::<_, Test>(
            "INSERT INTO tests (owner_id, title, json, answers, allow_retakes, pausable, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?)
             RETURNING id, title, json, answers, allow_retakes, pausable, folder_id, created_at",
        )
        .bind(owner)
        .bind(title)
        .bind(json)
        .bind(answers)
        .bind(allow_retakes)
        .bind(pausable)
        .bind(now)
        .fetch_one(&self.pool)
        .await?;
        Ok(test)
    }

    /// Все тесты библиотеки этого кабинета, новые сверху.
    pub async fn tests(&self) -> Result<Vec<Test>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Test>(sqlx::AssertSqlSafe(format!(
            "SELECT id, title, json, answers, allow_retakes, pausable, folder_id, created_at
             FROM tests WHERE ({filter}) ORDER BY id DESC"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let tests = query.fetch_all(&self.pool).await?;
        Ok(tests)
    }

    /// Тест этого кабинета; чужой id выглядит отсутствующим.
    pub async fn test_by_id(&self, id: i64) -> Result<Option<Test>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, Test>(sqlx::AssertSqlSafe(format!(
            "SELECT id, title, json, answers, allow_retakes, pausable, folder_id, created_at
             FROM tests WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let test = query.fetch_optional(&self.pool).await?;
        Ok(test)
    }

    /// Обновляет библиотечный тест; назначения хранят свои снимки и не меняются.
    /// Возвращает `false`, если теста нет или он чужой.
    pub async fn update_test(
        &self,
        id: i64,
        title: &str,
        json: &str,
        answers: &str,
        allow_retakes: bool,
        pausable: bool,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE tests SET title = ?, json = ?, answers = ?, allow_retakes = ?, pausable = ?
             WHERE id = ? AND ({filter})"
        )))
        .bind(title)
        .bind(json)
        .bind(answers)
        .bind(allow_retakes)
        .bind(pausable)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Удаляет тест; сервис сначала проверяет, что назначений нет.
    /// Чужой id выглядит отсутствующим.
    pub async fn delete_test(&self, id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "DELETE FROM tests WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Сколько раз тест этого кабинета назначен.
    pub async fn test_assignment_count(&self, test_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM test_assignments WHERE test_id = ? AND ({filter})"
        )))
        .bind(test_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Создаёт папку в библиотеке этого кабинета. Имя приходит без пробелов
    /// по краям; `None` — папка с таким именем (без учёта регистра) уже есть.
    pub async fn create_test_folder(
        &self,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<TestFolder>> {
        let owner = self.people_owner().await?;
        let folder = sqlx::query_as::<_, TestFolder>(
            "INSERT INTO test_folders (owner_id, name, name_key, created_at)
             VALUES (?, ?, ?, ?)
             ON CONFLICT DO NOTHING
             RETURNING id, name",
        )
        .bind(owner)
        .bind(name)
        .bind(name.to_lowercase())
        .bind(now)
        .fetch_optional(&self.pool)
        .await?;
        Ok(folder)
    }

    /// Все папки библиотеки этого кабинета по имени.
    pub async fn test_folders(&self) -> Result<Vec<TestFolder>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, TestFolder>(sqlx::AssertSqlSafe(format!(
            "SELECT id, name FROM test_folders WHERE ({filter}) ORDER BY name, id"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        Ok(query.fetch_all(&self.pool).await?)
    }

    /// Переносит тест в папку (`Some`) или убирает из папки (`None`).
    /// Тест и папка проверяются и меняются в одной транзакции: отсутствие
    /// или чужой кабинет различаются итогом, а не текстом ошибки.
    pub async fn set_test_folder(
        &self,
        test_id: i64,
        folder_id: Option<i64>,
    ) -> Result<FolderMove> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "tests", test_id, owner).await? {
            return Ok(FolderMove::TestNotFound);
        }
        if let Some(folder_id) = folder_id {
            if !owned_row_on(&mut *tx, "test_folders", folder_id, owner).await? {
                return Ok(FolderMove::FolderNotFound);
            }
        }
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE tests SET folder_id = ? WHERE id = ? AND ({filter})"
        )))
        .bind(folder_id)
        .bind(test_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(FolderMove::Moved)
    }

    /// Назначает тест ученикам: по строке на ученика со снимком json+answers.
    /// Все строки в одной транзакции: группа раскрывается целиком или никак.
    /// Тест, ученик и урок должны быть своего кабинета, иначе ошибка
    /// `тест вне кабинета` / `ученик вне кабинета` / `урок вне кабинета`
    /// и ни одной строки.
    pub async fn assign_test(
        &self,
        test_id: i64,
        student_ids: &[i64],
        lesson_id: Option<i64>,
        json: &str,
        answers: &str,
        now: DateTime<Utc>,
    ) -> Result<Vec<TestAssignment>> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "tests", test_id, owner).await? {
            bail!("тест вне кабинета: {test_id}");
        }
        for &student_id in student_ids {
            if !owned_row_on(&mut *tx, "students", student_id, owner).await? {
                bail!("ученик вне кабинета: {student_id}");
            }
        }
        if let Some(lesson_id) = lesson_id {
            if !owned_row_on(&mut *tx, "lessons", lesson_id, owner).await? {
                bail!("урок вне кабинета: {lesson_id}");
            }
        }
        let mut assignments = Vec::with_capacity(student_ids.len());
        for &student_id in student_ids {
            let assignment = sqlx::query_as::<_, TestAssignment>(
                "INSERT INTO test_assignments
                     (owner_id, test_id, student_id, lesson_id, json, answers, created_at,
                      attempt_token)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 RETURNING id, test_id, student_id, lesson_id, json, answers, created_at,
                           draft, paused_at, attempt_version, attempt_token",
            )
            .bind(owner)
            .bind(test_id)
            .bind(student_id)
            .bind(lesson_id)
            .bind(json)
            .bind(answers)
            .bind(now)
            .bind(new_attempt_token())
            .fetch_one(&mut *tx)
            .await?;
            assignments.push(assignment);
        }
        tx.commit().await?;
        Ok(assignments)
    }

    /// Назначение этого кабинета; чужой id выглядит отсутствующим.
    pub async fn assignment(&self, id: i64) -> Result<Option<TestAssignment>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, TestAssignment>(sqlx::AssertSqlSafe(format!(
            "SELECT id, test_id, student_id, lesson_id, json, answers, created_at,
                    draft, paused_at, attempt_version, attempt_token
             FROM test_assignments WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let assignment = query.fetch_optional(&self.pool).await?;
        Ok(assignment)
    }

    /// Ставит попытку на паузу: сохраняет черновик ответов и время.
    /// Вся проверка версии, паузы, разрешения и последней сдачи идёт под
    /// одним write-lock. Повтор с текущей версией на уже приостановленной
    /// попытке — чтение без записи. Возвращает назначение и флаг `pausable`.
    pub async fn pause_attempt(
        &self,
        assignment_id: i64,
        student_id: i64,
        identity: AssignmentIdentity,
        draft: &str,
        expected_version: i64,
        now: DateTime<Utc>,
    ) -> Result<Result<(TestAssignment, bool), AttemptRefusal>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) =
            student_assignment_on(&mut *tx, assignment_id, student_id, filter, owner).await?
        else {
            return Ok(Err(AttemptRefusal::Missing));
        };
        if !identity.matches(&row) {
            return Ok(Err(AttemptRefusal::Missing));
        }
        let (pausable, allow_retakes): (bool, bool) = sqlx::query_as(
            "SELECT pausable, allow_retakes FROM tests WHERE id = ?",
        )
        .bind(row.test_id)
        .fetch_one(&mut *tx)
        .await?;
        if expected_version != row.attempt_version {
            return Ok(Err(AttemptRefusal::Changed));
        }
        if row.paused_at.is_some() {
            tx.commit().await?;
            return Ok(Ok((row, pausable)));
        }
        if !pausable {
            return Ok(Err(AttemptRefusal::NotPausable));
        }
        let latest = latest_status_on(&mut *tx, assignment_id, filter, owner).await?;
        if let Some(refusal) = attempt_refusal(allow_retakes, latest) {
            return Ok(Err(refusal));
        }
        let row = sqlx::query_as::<_, TestAssignment>(
            "UPDATE test_assignments
             SET draft = ?, paused_at = ?, attempt_version = attempt_version + 1
             WHERE id = ? AND attempt_version = ?
             RETURNING id, test_id, student_id, lesson_id, json, answers, created_at,
                       draft, paused_at, attempt_version, attempt_token",
        )
        .bind(draft)
        .bind(now)
        .bind(assignment_id)
        .bind(expected_version)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok((row, pausable)))
    }

    /// Снимает паузу, сохраняя черновик: после перезагрузки ответы ещё нужны.
    /// Повтор с текущей версией на неприостановленной попытке — чтение без
    /// записи. Проверенная или закрытая попытка не продолжается.
    pub async fn resume_attempt(
        &self,
        assignment_id: i64,
        student_id: i64,
        identity: AssignmentIdentity,
        expected_version: i64,
    ) -> Result<Result<(TestAssignment, bool), AttemptRefusal>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) =
            student_assignment_on(&mut *tx, assignment_id, student_id, filter, owner).await?
        else {
            return Ok(Err(AttemptRefusal::Missing));
        };
        if !identity.matches(&row) {
            return Ok(Err(AttemptRefusal::Missing));
        }
        let (pausable, allow_retakes): (bool, bool) = sqlx::query_as(
            "SELECT pausable, allow_retakes FROM tests WHERE id = ?",
        )
        .bind(row.test_id)
        .fetch_one(&mut *tx)
        .await?;
        if expected_version != row.attempt_version {
            return Ok(Err(AttemptRefusal::Changed));
        }
        if row.paused_at.is_none() {
            tx.commit().await?;
            return Ok(Ok((row, pausable)));
        }
        let latest = latest_status_on(&mut *tx, assignment_id, filter, owner).await?;
        if let Some(refusal) = attempt_refusal(allow_retakes, latest) {
            return Ok(Err(refusal));
        }
        let row = sqlx::query_as::<_, TestAssignment>(
            "UPDATE test_assignments
             SET paused_at = NULL, attempt_version = attempt_version + 1
             WHERE id = ? AND attempt_version = ?
             RETURNING id, test_id, student_id, lesson_id, json, answers, created_at,
                       draft, paused_at, attempt_version, attempt_token",
        )
        .bind(assignment_id)
        .bind(expected_version)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok((row, pausable)))
    }

    /// Записывает сдачу с атомарной проверкой паузы, закрытой попытки, проверки
    /// и версии. Черновик и пауза снимаются, версия растёт.
    pub async fn submit_attempt(
        &self,
        assignment_id: i64,
        student_id: i64,
        identity: AssignmentIdentity,
        answers: &str,
        auto_score: Option<i64>,
        auto_total: Option<i64>,
        expected_version: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<Result<TestSubmission, AttemptRefusal>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) =
            student_assignment_on(&mut *tx, assignment_id, student_id, filter, owner).await?
        else {
            return Ok(Err(AttemptRefusal::Missing));
        };
        if !identity.matches(&row) {
            return Ok(Err(AttemptRefusal::Missing));
        }
        let allow_retakes: bool =
            sqlx::query_scalar("SELECT allow_retakes FROM tests WHERE id = ?")
                .bind(row.test_id)
                .fetch_one(&mut *tx)
                .await?;
        if row.paused_at.is_some() {
            return Ok(Err(AttemptRefusal::Paused));
        }
        let latest = latest_status_on(&mut *tx, assignment_id, filter, owner).await?;
        if let Some(refusal) = attempt_refusal(allow_retakes, latest) {
            return Ok(Err(refusal));
        }
        if let Some(expected) = expected_version {
            if expected != row.attempt_version {
                return Ok(Err(AttemptRefusal::Changed));
            }
        }
        let submission = insert_submission_on(
            &mut *tx, owner, assignment_id, answers, auto_score, auto_total, now,
        )
        .await?;
        sqlx::query(
            "UPDATE test_assignments
             SET draft = NULL, paused_at = NULL, attempt_version = attempt_version + 1
             WHERE id = ?",
        )
        .bind(assignment_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok(submission))
    }

    /// Детали назначения из одного снапшота: строка попытки, строка списка
    /// (живой `pausable`) и последняя сдача читаются в одной транзакции, поэтому
    /// черновик и версия не расходятся с `submission`.
    pub async fn assignment_state(
        &self,
        id: i64,
    ) -> Result<Option<(AssignmentInfo, TestAssignment, Option<TestSubmission>)>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN DEFERRED").await?;
        let Some(assignment) = assignment_row_on(&mut *tx, id, filter, owner).await? else {
            return Ok(None);
        };
        let sql = format!(
            "{} WHERE a.id = ? AND (a.{})",
            assignment_info_sql(""),
            filter
        );
        let mut query =
            sqlx::query_as::<_, AssignmentInfo>(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let info = query.fetch_one(&mut *tx).await?;
        let submission = latest_submission_on(&mut *tx, id, filter, owner).await?;
        tx.commit().await?;
        Ok(Some((info, assignment, submission)))
    }

    /// Назначения теста с последней сдачей каждого ученика, по порядку назначения.
    pub async fn assignments_for_test(&self, test_id: i64) -> Result<Vec<AssignmentInfo>> {
        let owner = self.people_owner().await?;
        assignment_infos(&self.pool, "a.test_id = ?", test_id, owner).await
    }

    /// Назначения ученика, новые сверху; чужой ученик выглядит отсутствующим.
    pub async fn assignments_for_student(&self, student_id: i64) -> Result<Vec<AssignmentInfo>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "{} WHERE a.student_id = ? AND (a.{}) ORDER BY a.id DESC",
            assignment_info_sql(""),
            people_filter(owner)
        );
        let mut query =
            sqlx::query_as::<_, AssignmentInfo>(sqlx::AssertSqlSafe(sql)).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Назначения к уроку: все или только одного ученика. Чужой урок или
    /// ученик выглядит отсутствующим.
    pub async fn assignments_for_lesson(
        &self,
        lesson_id: i64,
        student_id: Option<i64>,
    ) -> Result<Vec<AssignmentInfo>> {
        let owner = self.people_owner().await?;
        let rows = match student_id {
            Some(id) => {
                let sql = format!(
                    "{} WHERE a.lesson_id = ? AND a.student_id = ? AND (a.{}) ORDER BY a.id",
                    assignment_info_sql(""),
                    people_filter(owner)
                );
                let mut query =
                    sqlx::query_as::<_, AssignmentInfo>(sqlx::AssertSqlSafe(sql))
                        .bind(lesson_id)
                        .bind(id);
                if let Some(owner) = owner {
                    query = query.bind(owner);
                }
                query.fetch_all(&self.pool).await?
            }
            None => assignment_infos(&self.pool, "a.lesson_id = ?", lesson_id, owner).await?,
        };
        Ok(rows)
    }

    /// Удаляет назначение вместе с загрузками и сдачами (сервис сначала
    /// проверяет, что сдач нет; загрузки могли остаться без сдачи).
    /// Чужое назначение не удаляется: `false`, строки на месте.
    pub async fn delete_assignment(&self, id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "test_assignments", id, owner).await? {
            return Ok(false);
        }
        sqlx::query("DELETE FROM test_uploads WHERE assignment_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM test_submissions WHERE assignment_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let result = sqlx::query("DELETE FROM test_assignments WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(result.rows_affected() > 0)
    }

    /// Последняя сдача назначения (при повторных сдачах считается она).
    /// Чужое назначение выглядит отсутствующим.
    pub async fn latest_submission(&self, assignment_id: i64) -> Result<Option<TestSubmission>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, TestSubmission>(sqlx::AssertSqlSafe(format!(
            "SELECT id, assignment_id, answers, auto_score, auto_total, grade, comment,
                    status, submitted_at, reviewed_at
             FROM test_submissions WHERE assignment_id = ? AND ({filter})
             ORDER BY id DESC LIMIT 1"
        )))
        .bind(assignment_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let submission = query.fetch_optional(&self.pool).await?;
        Ok(submission)
    }

    /// Число сдач назначения этого кабинета.
    pub async fn submission_count(&self, assignment_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM test_submissions WHERE assignment_id = ? AND ({filter})"
        )))
        .bind(assignment_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Записывает сдачу со статусом `submitted`. Чужое назначение — ошибка
    /// `назначение вне кабинета`, строка не пишется.
    /// Сырой путь только для тестов базы; сервис сдаёт через `submit_attempt`.
    #[cfg(test)]
    pub async fn add_submission(
        &self,
        assignment_id: i64,
        answers: &str,
        auto_score: Option<i64>,
        auto_total: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<TestSubmission> {
        let owner = self.people_owner().await?;
        // Проверка назначения и вставка — под одним write-lock: чужой id,
        // переиспользованный между проверкой и записью, не получит сдачу.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "test_assignments", assignment_id, owner).await? {
            bail!("назначение вне кабинета: {assignment_id}");
        }
        let submission = insert_submission_on(
            &mut *tx, owner, assignment_id, answers, auto_score, auto_total, now,
        )
        .await?;
        tx.commit().await?;
        Ok(submission)
    }

    /// Проверка репетитора: оценка и комментарий, статус `reviewed`.
    /// Возвращает `false`, если сдачи нет или она чужая.
    pub async fn review_submission(
        &self,
        id: i64,
        grade: &str,
        comment: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE test_submissions
             SET grade = ?, comment = ?, status = 'reviewed', reviewed_at = ?
             WHERE id = ? AND ({filter})"
        )))
        .bind(grade)
        .bind(comment)
        .bind(now)
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let result = query.execute(&self.pool).await?;
        Ok(result.rows_affected() > 0)
    }

    /// Записывает загруженный файл ответа, только для тестов базы: чужое
    /// назначение — ошибка `назначение вне кабинета`, строка не пишется.
    #[cfg(test)]
    pub async fn add_upload(
        &self,
        assignment_id: i64,
        question: &str,
        filename: &str,
        mime: &str,
        size: i64,
        path: &str,
        now: DateTime<Utc>,
    ) -> Result<TestUpload> {
        let owner = self.people_owner().await?;
        // Как и у сдачи: назначение проверяется и получает файл под одним
        // write-lock, поэтому переиспользованный id не станет чужим родителем.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "test_assignments", assignment_id, owner).await? {
            bail!("назначение вне кабинета: {assignment_id}");
        }
        let upload = insert_upload_on(
            &mut *tx, owner, assignment_id, question, filename, mime, size, path, now,
        )
        .await?;
        tx.commit().await?;
        Ok(upload)
    }

    /// Записывает загруженный файл ответа с атомарной проверкой ученика,
    /// паузы и закрытой попытки: вложение не переживёт паузу, начатую после
    /// проверки в сервисе.
    pub async fn add_attempt_upload(
        &self,
        assignment_id: i64,
        student_id: i64,
        identity: AssignmentIdentity,
        question: &str,
        filename: &str,
        mime: &str,
        size: i64,
        path: &str,
        now: DateTime<Utc>,
    ) -> Result<Result<TestUpload, AttemptRefusal>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let Some(row) =
            student_assignment_on(&mut *tx, assignment_id, student_id, filter, owner).await?
        else {
            return Ok(Err(AttemptRefusal::Missing));
        };
        if !identity.matches(&row) {
            return Ok(Err(AttemptRefusal::Missing));
        }
        let allow_retakes: bool =
            sqlx::query_scalar("SELECT allow_retakes FROM tests WHERE id = ?")
                .bind(row.test_id)
                .fetch_one(&mut *tx)
                .await?;
        if row.paused_at.is_some() {
            return Ok(Err(AttemptRefusal::Paused));
        }
        let latest = latest_status_on(&mut *tx, assignment_id, filter, owner).await?;
        if let Some(refusal) = attempt_refusal(allow_retakes, latest) {
            return Ok(Err(refusal));
        }
        let upload = insert_upload_on(
            &mut *tx, owner, assignment_id, question, filename, mime, size, path, now,
        )
        .await?;
        tx.commit().await?;
        Ok(Ok(upload))
    }

    /// Файл ответа этого кабинета; чужой id выглядит отсутствующим.
    pub async fn upload(&self, id: i64) -> Result<Option<TestUpload>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, TestUpload>(sqlx::AssertSqlSafe(format!(
            "SELECT id, assignment_id, question, filename, mime, size, path, created_at
             FROM test_uploads WHERE id = ? AND ({filter})"
        )))
        .bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let upload = query.fetch_optional(&self.pool).await?;
        Ok(upload)
    }

    /// Файлы назначения этого кабинета в порядке загрузки.
    pub async fn uploads_for_assignment(&self, assignment_id: i64) -> Result<Vec<TestUpload>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, TestUpload>(sqlx::AssertSqlSafe(format!(
            "SELECT id, assignment_id, question, filename, mime, size, path, created_at
             FROM test_uploads WHERE assignment_id = ? AND ({filter}) ORDER BY id"
        )))
        .bind(assignment_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let uploads = query.fetch_all(&self.pool).await?;
        Ok(uploads)
    }

    /// Сколько тестов этого кабинета назначено к уроку (всем ученикам).
    pub async fn lesson_test_count(&self, lesson_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM test_assignments WHERE lesson_id = ? AND ({filter})"
        )))
        .bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Сколько тестов этого кабинета назначено к уроку одному ученику.
    pub async fn student_lesson_test_count(
        &self,
        lesson_id: i64,
        student_id: i64,
    ) -> Result<i64> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM test_assignments
             WHERE lesson_id = ? AND student_id = ? AND ({filter})"
        )))
        .bind(lesson_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }

    /// Активные уроки этого кабинета для ученика или группы, начинающиеся не раньше
    /// `from`: для выбора урока при назначении теста.
    pub async fn target_lessons_from(
        &self,
        who: Who,
        from: DateTime<Utc>,
    ) -> Result<Vec<LessonDetails>> {
        let owner = self.people_owner().await?;
        let sql = match (who, owner) {
            (Who::Student(_), Some(_)) => {
                target_lessons_sql!("l.student_id = ? AND l.owner_id = ?")
            }
            (Who::Student(_), None) => {
                target_lessons_sql!("l.student_id = ? AND l.owner_id IS NULL")
            }
            (Who::Group(_), Some(_)) => target_lessons_sql!("l.group_id = ? AND l.owner_id = ?"),
            (Who::Group(_), None) => {
                target_lessons_sql!("l.group_id = ? AND l.owner_id IS NULL")
            }
        };
        let id = match who {
            Who::Student(id) | Who::Group(id) => id,
        };
        let mut query = sqlx::query_as::<_, LessonDetails>(sql).bind(from).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let lessons = query.fetch_all(&self.pool).await?;
        Ok(lessons)
    }

    /// Новый счёт за пакет занятий. `now` — момент создания (UTC); доли секунды
    /// отбрасываются, как у всех времён в базе. Проверки сумм и серии — на сервисе;
    /// здесь отрицательная сумма, нулевое число занятий или несуществующий ученик
    /// дают ошибку базы (CHECK и внешний ключ). `lesson_id` — счёт за один урок
    /// (per_lesson); проверки на сервисе. Чужой ученик или урок отвергаются до
    /// вставки: `ученик вне кабинета` / `урок вне кабинета`.
    pub async fn add_payment(
        &self,
        student_id: i64,
        series_id: Option<i64>,
        lesson_id: Option<i64>,
        lessons: i64,
        amount: i64,
        due: NaiveDate,
        now: DateTime<Utc>,
    ) -> Result<Payment> {
        let owner = self.people_owner().await?;
        if !owned_row_on(&self.pool, "students", student_id, owner).await? {
            bail!("ученик вне кабинета: {student_id}");
        }
        if let Some(lesson_id) = lesson_id {
            if !owned_row_on(&self.pool, "lessons", lesson_id, owner).await? {
                bail!("урок вне кабинета: {lesson_id}");
            }
        }
        let payment = sqlx::query_as::<_, Payment>(
            "INSERT INTO payments
                (owner_id, student_id, series_id, lesson_id, lessons, amount, due, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             RETURNING id, student_id, series_id, lesson_id, lessons, amount, due, paid, paid_at, created_at",
        )
        .bind(owner)
        .bind(student_id)
        .bind(series_id)
        .bind(lesson_id)
        .bind(lessons)
        .bind(amount)
        .bind(due)
        .bind(now.trunc_subsecs(0))
        .fetch_one(&self.pool)
        .await?;
        Ok(payment)
    }

    /// Счета ученика, новые сверху (id по убыванию); чужие счета не видны.
    pub async fn payments_for_student(&self, student_id: i64) -> Result<Vec<Payment>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT id, student_id, series_id, lesson_id, lessons, amount, due, paid, paid_at, created_at
             FROM payments WHERE student_id = ? AND ({}) ORDER BY id DESC",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Payment>(sqlx::AssertSqlSafe(sql)).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let payments = query.fetch_all(&self.pool).await?;
        Ok(payments)
    }

    /// Счёт по id; `None`, если его нет или он чужой.
    pub async fn payment_by_id(&self, id: i64) -> Result<Option<Payment>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT id, student_id, series_id, lesson_id, lessons, amount, due, paid, paid_at, created_at
             FROM payments WHERE id = ? AND ({})",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Payment>(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let payment = query.fetch_optional(&self.pool).await?;
        Ok(payment)
    }

    /// Частичная правка счёта. Оплата ставит `paid_at` только при переходе
    /// «не оплачен → оплачен», снятие оплаты очищает его; правка остальных полей
    /// `paid_at` не трогает. `None` — счёта с таким id нет или он чужой.
    pub async fn update_payment(
        &self,
        id: i64,
        patch: &PaymentPatch,
        now: DateTime<Utc>,
    ) -> Result<Option<Payment>> {
        let owner = self.people_owner().await?;
        update_payment(&self.pool, owner, id, patch, now).await
    }

    /// Частичная правка счёта с per_lesson-списанием в одной транзакции
    /// `BEGIN IMMEDIATE`: если после правки счёт за урок (`lesson_id`) оплачен,
    /// добавляется строка журнала `paid`/−1 (INSERT OR IGNORE — повторная оплата
    /// вторую строку не создаёт). Снятие оплаты строку не убирает. `None` — счёта
    /// нет или он чужой.
    pub async fn update_payment_with_consumption(
        &self,
        id: i64,
        patch: &PaymentPatch,
        now: DateTime<Utc>,
    ) -> Result<Option<Payment>> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let payment = update_payment(&mut *tx, owner, id, patch, now).await?;
        if let Some(p) = &payment {
            if p.paid {
                if let Some(lesson_id) = p.lesson_id {
                    // Пара фиксирована планом: paid/−1. bool не нужен: false — пара
                    // уже имела строку (идемпотентный пропуск, UNIQUE).
                    insert_consumption(
                        &mut *tx,
                        owner,
                        p.id,
                        Some(lesson_id),
                        p.student_id,
                        -1,
                        ConsumptionReason::Paid,
                        now,
                    )
                    .await?;
                }
            }
        }
        tx.commit().await?;
        Ok(payment)
    }

    /// Удаляет счёт вместе с отметками напоминаний, чеками и строками журнала.
    /// Файлы чеков на диске не трогает (это сервис). `false`, если счёта нет или
    /// он чужой. Дети удаляются по id счёта: владелец счёта владеет ими.
    pub async fn delete_payment(&self, id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "payments", id, owner).await? {
            return Ok(false);
        }
        sqlx::query("DELETE FROM payment_reminders_sent WHERE payment_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM payment_receipts WHERE payment_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM payment_consumptions WHERE payment_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM payments WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Текущий счёт ученика: последний неоплаченный, а если все оплачены —
    /// последний вообще. `None`, если счетов нет или они чужие.
    pub async fn current_payment(&self, student_id: i64) -> Result<Option<Payment>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT id, student_id, series_id, lesson_id, lessons, amount, due, paid, paid_at, created_at
             FROM payments WHERE student_id = ? AND ({}) ORDER BY paid, id DESC LIMIT 1",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Payment>(sqlx::AssertSqlSafe(sql)).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let payment = query.fetch_optional(&self.pool).await?;
        Ok(payment)
    }

    /// Остаток счёта: lessons плюс сумма delta журнала (списания отрицательны,
    /// ручная правка +1 возвращает занятие). None — счёта нет или он чужой.
    /// Оплаченность не проверяется: остаток считается у любого счёта; строки
    /// журнала другого владельца в остаток не входят.
    pub async fn payment_balance(&self, payment_id: i64) -> Result<Option<i64>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT p.lessons + COALESCE((SELECT SUM(c.delta) FROM payment_consumptions c
             WHERE c.payment_id = p.id AND c.owner_id IS p.owner_id), 0)
             FROM payments p WHERE p.id = ? AND (p.{})",
            people_filter(owner)
        );
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(payment_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let balance = query.fetch_optional(&self.pool).await?;
        Ok(balance)
    }

    /// FIFO: старейший оплаченный счёт с остатком > 0 (ORDER BY paid_at, id).
    /// `None`, если таких счетов нет или они чужие.
    pub async fn fifo_payment(&self, student_id: i64) -> Result<Option<Payment>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT p.id, p.student_id, p.series_id, p.lesson_id, p.lessons, p.amount, p.due, p.paid,
                    p.paid_at, p.created_at
             FROM payments p
             WHERE p.student_id = ? AND p.paid = 1
               AND p.lessons + COALESCE((SELECT SUM(c.delta) FROM payment_consumptions c
                                         WHERE c.payment_id = p.id
                                           AND c.owner_id IS p.owner_id), 0) > 0
               AND (p.{})
             ORDER BY p.paid_at, p.id LIMIT 1",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Payment>(sqlx::AssertSqlSafe(sql)).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let payment = query.fetch_optional(&self.pool).await?;
        Ok(payment)
    }

    /// Счёт за конкретный урок (per_lesson): последний созданный, оплаченный или нет.
    /// None — такого счёта нет. Статус урока и получателей проверяет сервис.
    pub async fn payment_for_lesson(&self, student_id: i64, lesson_id: i64) -> Result<Option<Payment>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT id, student_id, series_id, lesson_id, lessons, amount, due, paid, paid_at, created_at
             FROM payments WHERE student_id = ? AND lesson_id = ? AND ({})
             ORDER BY id DESC LIMIT 1",
            people_filter(owner)
        );
        let mut query =
            sqlx::query_as::<_, Payment>(sqlx::AssertSqlSafe(sql)).bind(student_id).bind(lesson_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let payment = query.fetch_optional(&self.pool).await?;
        Ok(payment)
    }

    /// Статистика оплат: оплачено за `[from, to)` по `paid_at` (границы месяца в UTC
    /// считает сервис) и не оплачено сейчас, без периода. Убранные из списка ученики
    /// тоже считаются: долг остаётся. Чужие счета не считаются.
    pub async fn payment_stats(
        &self,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<PaymentStats> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT
                COALESCE(SUM(CASE WHEN paid = 1 AND ? <= paid_at AND paid_at < ?
                    THEN 1 ELSE 0 END), 0) AS paid_count,
                COALESCE(SUM(CASE WHEN paid = 1 AND ? <= paid_at AND paid_at < ?
                    THEN amount ELSE 0 END), 0) AS paid_amount,
                COALESCE(SUM(CASE WHEN paid = 0 THEN 1 ELSE 0 END), 0) AS unpaid_count,
                COALESCE(SUM(CASE WHEN paid = 0 THEN amount ELSE 0 END), 0) AS unpaid_amount
             FROM payments WHERE ({})",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, PaymentStats>(sqlx::AssertSqlSafe(sql))
            .bind(from)
            .bind(to)
            .bind(from)
            .bind(to);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let stats = query.fetch_one(&self.pool).await?;
        Ok(stats)
    }

    /// Серии этого кабинета для ученика в форме счёта: свои уроки и уроки групп, где он
    /// участник, только активные, с числом активных уроков и началом самого раннего.
    /// `first` — в UTC; местную дату берёт сервис.
    pub async fn student_series(&self, student_id: i64) -> Result<Vec<SeriesOption>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, SeriesOption>(sqlx::AssertSqlSafe(format!(
            "SELECT l.series_id, COALESCE(s.name, '👥 ' || g.name) AS title,
                    COUNT(*) AS lessons, MIN(l.starts_at) AS first
             FROM lessons l
             LEFT JOIN students s ON s.id = l.student_id AND s.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND l.series_id IS NOT NULL
               AND (l.student_id = ?
                    OR l.group_id IN (SELECT m.group_id FROM group_members m
                                      WHERE m.student_id = ?
                                        AND m.owner_id IS l.owner_id
                                        AND EXISTS (SELECT 1 FROM students ms
                                                    WHERE ms.id = m.student_id
                                                      AND ms.owner_id IS l.owner_id)
                                        AND EXISTS (SELECT 1 FROM groups mg
                                                    WHERE mg.id = m.group_id
                                                      AND mg.owner_id IS l.owner_id)))
               AND (s.id IS NOT NULL OR g.id IS NOT NULL)
               AND (l.{filter})
             GROUP BY l.series_id
             ORDER BY first"
        )))
        .bind(student_id)
        .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let series = query.fetch_all(&self.pool).await?;
        Ok(series)
    }

    /// Неоплаченные счета активных учеников со сроком не позже `today + max_days`,
    /// включая просроченные, вместе с Telegram id ученика и самой близкой уже
    /// отправленной отметкой. Учеников без Telegram (user_id < 0) не отсеивает:
    /// это делает notify::send. Чужие счета, ученики и отметки не видны.
    pub async fn unpaid_payments_due(
        &self,
        today: NaiveDate,
        max_days: u64,
    ) -> Result<Vec<PaymentReminder>> {
        let days = i64::try_from(max_days)
            .map_err(|_| anyhow!("PAYMENT_REMINDER_DAYS не помещается в длительность: {max_days}"))?;
        let window = TimeDelta::try_days(days)
            .ok_or_else(|| anyhow!("PAYMENT_REMINDER_DAYS слишком велик: {max_days}"))?;
        let until = today.checked_add_signed(window).ok_or_else(|| {
            anyhow!("окно PAYMENT_REMINDER_DAYS выходит за допустимое время: {max_days}")
        })?;
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT p.*, s.user_id,
                    (SELECT MIN(r.days_before) FROM payment_reminders_sent r
                     WHERE r.payment_id = p.id AND r.owner_id IS p.owner_id) AS sent_days
             FROM payments p
             JOIN students s ON s.id = p.student_id AND s.owner_id IS p.owner_id
             WHERE p.paid = 0 AND s.active = 1 AND p.due <= ? AND (p.{})
             ORDER BY p.due, p.id",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, PaymentReminder>(sqlx::AssertSqlSafe(sql))
            .bind(until);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let payments = query.fetch_all(&self.pool).await?;
        Ok(payments)
    }

    /// Отмечает, что напоминание за `days_before` дней о счёте отправлено.
    /// `true` — отметку записал этот вызов, `false` — отметка за этот срок уже
    /// есть. Чужой счёт — `счёт вне кабинета`. Проверка счёта и отметка идут под
    /// одним write-lock. Существующая строка глобального ключа считается
    /// доставкой, даже если её владелец другой (переиспользованный id счёта):
    /// вызов ничего не меняет и возвращает `false`, повторно не отправляя.
    pub async fn mark_payment_reminded(&self, payment_id: i64, days_before: u64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "payments", payment_id, owner).await? {
            bail!("счёт вне кабинета: {payment_id}");
        }
        let existing: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM payment_reminders_sent
             WHERE payment_id = ? AND days_before = ?",
        )
        .bind(payment_id)
        .bind(days_before as i64)
        .fetch_optional(&mut *tx)
        .await?;
        let recorded = match existing {
            Some(_) => false,
            None => {
                sqlx::query(
                    "INSERT INTO payment_reminders_sent (payment_id, days_before, owner_id)
                     VALUES (?, ?, ?)",
                )
                .bind(payment_id)
                .bind(days_before as i64)
                .bind(owner)
                .execute(&mut *tx)
                .await?;
                true
            }
        };
        tx.commit().await?;
        Ok(recorded)
    }

    /// Реквизиты кабинета для оплаты: своя строка или прежняя строка без
    /// владельца в базе без кабинетов. Отсутствие строки читается как все поля
    /// `None` (строка не создаётся); чужая строка не видна.
    pub async fn payment_settings(&self) -> Result<PaymentSettings> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT phone, qr_path, qr_filename, qr_mime, qr_size
             FROM payment_settings WHERE ({})",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, PaymentSettings>(sqlx::AssertSqlSafe(sql));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        Ok(query.fetch_optional(&self.pool).await?.unwrap_or_default())
    }

    /// Телефон хранится как передан: trim и пустая строка — на сервисе.
    /// `None` стирает телефон. Своя строка создаётся лениво; безликое
    /// бесхозное состояние базы без кабинетов сохраняет прежнюю строку.
    pub async fn set_payment_phone(&self, phone: Option<&str>) -> Result<()> {
        let owner = self.people_owner().await?;
        sqlx::query(
            "INSERT INTO payment_settings (owner_id, phone) VALUES (?, ?)
             ON CONFLICT DO UPDATE SET phone = excluded.phone",
        )
        .bind(owner)
        .bind(phone)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Заменяет QR целиком; своя строка создаётся лениво. Телефон не трогает,
    /// чужую строку тоже.
    pub async fn set_payment_qr(
        &self,
        path: &str,
        filename: &str,
        mime: &str,
        size: i64,
    ) -> Result<()> {
        let owner = self.people_owner().await?;
        sqlx::query(
            "INSERT INTO payment_settings (owner_id, qr_path, qr_filename, qr_mime, qr_size)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET qr_path = excluded.qr_path,
                qr_filename = excluded.qr_filename, qr_mime = excluded.qr_mime,
                qr_size = excluded.qr_size",
        )
        .bind(owner)
        .bind(path)
        .bind(filename)
        .bind(mime)
        .bind(size)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Обнуляет все четыре QR-поля своей строки; телефон не трогает. Без строки
    /// — ничего не делает.
    pub async fn clear_payment_qr(&self) -> Result<()> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "UPDATE payment_settings SET qr_path = NULL, qr_filename = NULL, qr_mime = NULL,
                qr_size = NULL WHERE ({})",
            people_filter(owner)
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        query.execute(&self.pool).await?;
        Ok(())
    }

    /// Настройки расписания этого кабинета: одна строка на репетитора плюс
    /// безвладельная строка режима без кабинетов. Пустая база — `None`, чтение
    /// строку не создаёт; чужая строка выглядит отсутствующей, а безвладельный
    /// дескриптор при нескольких кабинетах отказывает.
    pub async fn app_settings(&self) -> Result<Option<AppSettings>> {
        let owner = self.people_owner().await?;
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, AppSettings>(sqlx::AssertSqlSafe(format!(
            "SELECT digest_time, timezone, work_start, work_end, step_minutes,
                    lesson_minutes, reminder_minutes, payment_reminder_days,
                    homework_reminder_hours
             FROM app_settings WHERE ({filter})"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let settings = query.fetch_optional(&self.pool).await?;
        Ok(settings)
    }

    /// Засевает строку настроек этого кабинета, если её ещё нет, и возвращает
    /// актуальную. Существующую строку не трогает: env — только seed первого
    /// старта.
    pub async fn ensure_app_settings(&self, seed: &AppSettings) -> Result<AppSettings> {
        let owner = self.people_owner().await?;
        insert_app_settings(&self.pool, owner, seed).await?;
        // После INSERT строка обязана быть; fetch_one вернёт ошибку, если её нет.
        let filter = people_filter(owner);
        let mut query = sqlx::query_as::<_, AppSettings>(sqlx::AssertSqlSafe(format!(
            "SELECT digest_time, timezone, work_start, work_end, step_minutes,
                    lesson_minutes, reminder_minutes, payment_reminder_days,
                    homework_reminder_hours
             FROM app_settings WHERE ({filter})"
        )));
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let stored = query.fetch_one(&self.pool).await?;
        Ok(stored)
    }

    /// Полностью заменяет строку настроек этого кабинета (все девять колонок);
    /// строка создаётся, если её нет. Чужую строку не видит и не меняет.
    pub async fn save_app_settings(&self, settings: &AppSettings) -> Result<()> {
        let owner = self.people_owner().await?;
        sqlx::query(
            "INSERT INTO app_settings (owner_id, digest_time, timezone, work_start, work_end,
                 step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
                 homework_reminder_hours)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT DO UPDATE SET
                 digest_time = excluded.digest_time,
                 timezone = excluded.timezone,
                 work_start = excluded.work_start,
                 work_end = excluded.work_end,
                 step_minutes = excluded.step_minutes,
                 lesson_minutes = excluded.lesson_minutes,
                 reminder_minutes = excluded.reminder_minutes,
                 payment_reminder_days = excluded.payment_reminder_days,
                 homework_reminder_hours = excluded.homework_reminder_hours",
        )
        .bind(owner)
        .bind(&settings.digest_time)
        .bind(&settings.timezone)
        .bind(&settings.work_start)
        .bind(&settings.work_end)
        .bind(settings.step_minutes)
        .bind(settings.lesson_minutes)
        .bind(&settings.reminder_minutes)
        .bind(&settings.payment_reminder_days)
        .bind(&settings.homework_reminder_hours)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Предупреждение «не смогу» об уроке, идемпотентно на пару (урок, ученик):
    /// `true` — строка создана этим вызовом, `false` — своя строка уже была,
    /// исходное время сохраняется. Чужой урок или ученик — ошибка
    /// `урок вне кабинета` / `ученик вне кабинета`; пару, занятую строкой другого
    /// кабинета, не выдаёт за «уже записано». Статус урока и права проверяет
    /// сервис, не база.
    pub async fn add_lesson_warning(
        &self,
        lesson_id: i64,
        student_id: i64,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        if !owned_row_on(&self.pool, "lessons", lesson_id, owner).await? {
            bail!("урок вне кабинета: {lesson_id}");
        }
        if !owned_row_on(&self.pool, "students", student_id, owner).await? {
            bail!("ученик вне кабинета: {student_id}");
        }
        let result = sqlx::query(
            "INSERT OR IGNORE INTO lesson_warnings (lesson_id, student_id, warned_at, owner_id)
             VALUES (?, ?, ?, ?)",
        )
        .bind(lesson_id)
        .bind(student_id)
        .bind(now.trunc_subsecs(0))
        .bind(owner)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() > 0 {
            return Ok(true);
        }
        let sql = format!(
            "SELECT 1 FROM lesson_warnings WHERE lesson_id = ? AND student_id = ? AND ({})",
            people_filter(owner)
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(lesson_id).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        if query.fetch_optional(&self.pool).await?.is_some() {
            return Ok(false);
        }
        bail!(
            "предупреждение принадлежит другому кабинету: урок {lesson_id}, ученик {student_id}"
        );
    }

    /// Было ли предупреждение об этом уроке от этого ученика; чужая строка не видна.
    pub async fn lesson_warning_exists(&self, lesson_id: i64, student_id: i64) -> Result<bool> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT 1 FROM lesson_warnings WHERE lesson_id = ? AND student_id = ? AND ({}) LIMIT 1",
            people_filter(owner)
        );
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
            .bind(lesson_id)
            .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        Ok(query.fetch_optional(&self.pool).await?.is_some())
    }

    /// Предупреждение «не смогу» с временем; `None`, если его не было или оно чужое.
    pub async fn lesson_warning(
        &self,
        lesson_id: i64,
        student_id: i64,
    ) -> Result<Option<LessonWarning>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT lesson_id, student_id, warned_at FROM lesson_warnings
             WHERE lesson_id = ? AND student_id = ? AND ({})",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, LessonWarning>(sqlx::AssertSqlSafe(sql))
            .bind(lesson_id)
            .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let warning = query.fetch_optional(&self.pool).await?;
        Ok(warning)
    }

    /// INSERT OR IGNORE. `true` — строка создана этим вызовом; `false` — пара
    /// (lesson_id, student_id) уже имела свою строку журнала (идемпотентный
    /// пропуск, UNIQUE). Чужой счёт, урок или ученик отвергаются до вставки.
    /// Пару, занятую строкой другого кабинета, не выдаёт за «уже записано».
    /// Вызывающий обязан передавать допустимые пары delta/reason: INSERT OR IGNORE
    /// молча пропускает и нарушения CHECK (delta вне −1/0/1, неизвестный reason),
    /// возвращая тот же `false`. Пары фиксированы планом: attended −1,
    /// absence_burn −1, paid −1, pending 0, forgiven 0, manual ±1.
    pub async fn insert_consumption(
        &self,
        payment_id: i64,
        lesson_id: Option<i64>,
        student_id: i64,
        delta: i64,
        reason: ConsumptionReason,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let owner = self.people_owner().await?;
        // Проверки владельцев и INSERT OR IGNORE — одна write-транзакция:
        // отдельное соединение без транзакции оставляло гонку с переиспользованием id.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        let inserted = insert_consumption(
            &mut *tx,
            owner,
            payment_id,
            lesson_id,
            student_id,
            delta,
            reason,
            now,
        )
        .await?;
        tx.commit().await?;
        Ok(inserted)
    }

    /// Ручная правка ±1: reason 'manual', урок NULL. Чужой счёт или ученик
    /// отвергаются до вставки. Проверки «счёт ученика, оплачен, остаток» — в
    /// сервисе, не в базе.
    pub async fn add_manual_consumption(
        &self,
        payment_id: i64,
        student_id: i64,
        delta: i64,
        now: DateTime<Utc>,
    ) -> Result<Consumption> {
        let owner = self.people_owner().await?;
        // Счёт, ученик и строка журнала — под одним write-lock, чтобы
        // переиспользованный id не связал списание с чужим родителем.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "payments", payment_id, owner).await? {
            bail!("счёт вне кабинета: {payment_id}");
        }
        if !owned_row_on(&mut *tx, "students", student_id, owner).await? {
            bail!("ученик вне кабинета: {student_id}");
        }
        let consumption = sqlx::query_as::<_, Consumption>(
            "INSERT INTO payment_consumptions
                (owner_id, payment_id, lesson_id, student_id, delta, reason, created_at)
             VALUES (?, ?, NULL, ?, ?, 'manual', ?)
             RETURNING id, payment_id, lesson_id, student_id, delta, reason, created_at",
        )
        .bind(owner)
        .bind(payment_id)
        .bind(student_id)
        .bind(delta)
        .bind(now.trunc_subsecs(0))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(consumption)
    }

    /// «Списать»: pending → absence_burn/−1, payment_id заменяется на переданный
    /// (FIFO на момент решения). None — строки нет, она не pending или чужая;
    /// чужой целевой счёт — `счёт вне кабинета`.
    pub async fn burn_pending(&self, id: i64, payment_id: i64) -> Result<Option<Consumption>> {
        let owner = self.people_owner().await?;
        // Целевой счёт проверяется в той же write-транзакции, что переносит
        // pending-строку: переиспользованный id счёта не станет чужим.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "payments", payment_id, owner).await? {
            bail!("счёт вне кабинета: {payment_id}");
        }
        let sql = format!(
            "UPDATE payment_consumptions SET reason = 'absence_burn', delta = -1, payment_id = ?
             WHERE id = ? AND reason = 'pending' AND ({})
             RETURNING id, payment_id, lesson_id, student_id, delta, reason, created_at",
            people_filter(owner)
        );
        let mut query =
            sqlx::query_as::<_, Consumption>(sqlx::AssertSqlSafe(sql)).bind(payment_id).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let consumption = query.fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        Ok(consumption)
    }

    /// «Простить»: pending → forgiven/0; payment_id и created_at не меняются.
    /// None — строки нет, она не pending или чужая.
    pub async fn forgive_pending(&self, id: i64) -> Result<Option<Consumption>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "UPDATE payment_consumptions SET reason = 'forgiven', delta = 0
             WHERE id = ? AND reason = 'pending' AND ({})
             RETURNING id, payment_id, lesson_id, student_id, delta, reason, created_at",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Consumption>(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let consumption = query.fetch_optional(&self.pool).await?;
        Ok(consumption)
    }

    /// Строка журнала по id; `None`, если её нет или она чужая, а также если
    /// счёт, ученик или урок строки принадлежат другому кабинету (повреждённая
    /// строка с валидными внешними ключами не читается).
    pub async fn consumption_by_id(&self, id: i64) -> Result<Option<Consumption>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT c.id, c.payment_id, c.lesson_id, c.student_id, c.delta, c.reason,
                    c.created_at
             FROM payment_consumptions c
             JOIN payments p ON p.id = c.payment_id AND p.owner_id IS c.owner_id
             JOIN students s ON s.id = c.student_id AND s.owner_id IS c.owner_id
             LEFT JOIN lessons l ON l.id = c.lesson_id AND l.owner_id IS c.owner_id
             WHERE c.id = ? AND (c.{})
               AND (c.lesson_id IS NULL OR l.id IS NOT NULL)",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Consumption>(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let consumption = query.fetch_optional(&self.pool).await?;
        Ok(consumption)
    }

    /// Строка журнала по уроку и ученику (UNIQUE — не больше одной); чужая не
    /// видна, как и строка, чей счёт, урок или ученик принадлежит другому кабинету.
    pub async fn consumption_for_lesson(
        &self,
        lesson_id: i64,
        student_id: i64,
    ) -> Result<Option<Consumption>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT c.id, c.payment_id, c.lesson_id, c.student_id, c.delta, c.reason,
                    c.created_at
             FROM payment_consumptions c
             JOIN payments p ON p.id = c.payment_id AND p.owner_id IS c.owner_id
             JOIN students s ON s.id = c.student_id AND s.owner_id IS c.owner_id
             JOIN lessons l ON l.id = c.lesson_id AND l.owner_id IS c.owner_id
             WHERE c.lesson_id = ? AND c.student_id = ? AND (c.{})",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, Consumption>(sqlx::AssertSqlSafe(sql))
            .bind(lesson_id)
            .bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let consumption = query.fetch_optional(&self.pool).await?;
        Ok(consumption)
    }

    /// История списаний ученика, новые сверху, с началом урока; чужие строки,
    /// уроки и счета не видны, а строка с чужим родителем не читается.
    pub async fn consumptions_for_student(
        &self,
        student_id: i64,
    ) -> Result<Vec<ConsumptionHistory>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT c.id, c.payment_id, c.lesson_id, c.student_id, c.delta, c.reason, c.created_at,
                    l.starts_at AS lesson_start
             FROM payment_consumptions c
             JOIN students s ON s.id = c.student_id AND s.owner_id IS c.owner_id
             JOIN payments p ON p.id = c.payment_id AND p.owner_id IS c.owner_id
             LEFT JOIN lessons l ON l.id = c.lesson_id AND l.owner_id IS c.owner_id
             WHERE c.student_id = ? AND (c.{})
               AND (c.lesson_id IS NULL OR l.id IS NOT NULL)
             ORDER BY c.created_at DESC, c.id DESC",
            people_filter(owner)
        );
        let mut query =
            sqlx::query_as::<_, ConsumptionHistory>(sqlx::AssertSqlSafe(sql)).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Очередь pending-строк ученика, новые сверху, с именем и уроком; чужие
    /// строки и связанные строки не видны, включая строку с чужим счётом.
    pub async fn pending_consumptions(&self, student_id: i64) -> Result<Vec<PendingConsumption>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT c.id, c.student_id, s.name AS student_name, c.lesson_id,
                    l.starts_at AS lesson_start,
                    COALESCE(ls.name, '👥 ' || g.name) AS lesson_title, c.created_at
             FROM payment_consumptions c
             JOIN students s ON s.id = c.student_id AND s.owner_id IS c.owner_id
             JOIN payments p ON p.id = c.payment_id AND p.owner_id IS c.owner_id
             JOIN lessons l ON l.id = c.lesson_id AND l.owner_id IS c.owner_id
             LEFT JOIN students ls ON ls.id = l.student_id AND ls.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE c.student_id = ? AND c.reason = 'pending' AND c.lesson_id IS NOT NULL
               AND (c.{})
             ORDER BY c.created_at DESC, c.id DESC",
            people_filter(owner)
        );
        let mut query =
            sqlx::query_as::<_, PendingConsumption>(sqlx::AssertSqlSafe(sql)).bind(student_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Кандидаты для фоновой задачи: прошедшие (ends_at <= now) активные уроки
    /// с отметкой × активные участники в режиме package, без строки журнала.
    /// Предупреждённые пропуски возвращаются с warned = true — задача их пропускает.
    /// Ученик и группа принадлежат владельцу урока; чужие строки не видны.
    pub async fn consumption_candidates(&self, now: DateTime<Utc>) -> Result<Vec<ConsumptionCandidate>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT l.id AS lesson_id, s.id AS student_id, s.name AS student_name,
                    COALESCE(ls.name, '👥 ' || g.name) AS lesson_title, l.starts_at, l.attendance,
                    EXISTS (SELECT 1 FROM lesson_warnings w
                            WHERE w.lesson_id = l.id AND w.student_id = s.id
                              AND w.owner_id IS l.owner_id) AS warned
             FROM lessons l
             JOIN students s
               ON (s.id = l.student_id OR s.id IN (
                     SELECT m.student_id FROM group_members m
                     WHERE m.group_id = l.group_id AND m.owner_id IS l.owner_id
                       AND EXISTS (SELECT 1 FROM students ms
                                   WHERE ms.id = m.student_id AND ms.owner_id IS l.owner_id)
                       AND EXISTS (SELECT 1 FROM groups mg
                                   WHERE mg.id = m.group_id AND mg.owner_id IS l.owner_id)))
              AND s.owner_id IS l.owner_id
             LEFT JOIN students ls ON ls.id = l.student_id AND ls.owner_id IS l.owner_id
             LEFT JOIN groups g ON g.id = l.group_id AND g.owner_id IS l.owner_id
             WHERE l.status = 'active' AND s.active = 1
               AND l.ends_at <= ? AND l.attendance IS NOT NULL
               AND (CASE WHEN l.group_id IS NULL THEN s.payment_mode_individual
                         ELSE s.payment_mode_group END) = 'package'
               AND NOT EXISTS (SELECT 1 FROM payment_consumptions c
                               WHERE c.lesson_id = l.id AND c.student_id = s.id
                                 AND c.owner_id IS l.owner_id)
               AND (l.{})
             ORDER BY l.ends_at, l.id, s.name, s.id",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, ConsumptionCandidate>(sqlx::AssertSqlSafe(sql)).bind(now);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let rows = query.fetch_all(&self.pool).await?;
        Ok(rows)
    }

    /// Чек к счёту: файл на диске. Mime, права и принадлежность счёта проверяет
    /// сервис; чужой счёт отвергается до вставки. Владелец чека — владелец счёта.
    pub async fn add_receipt(
        &self,
        payment_id: i64,
        path: &str,
        filename: &str,
        mime: &str,
        size: i64,
        uploader_role: ReceiptRole,
        uploader_id: i64,
        now: DateTime<Utc>,
    ) -> Result<PaymentReceipt> {
        let owner = self.people_owner().await?;
        // Счёт и его чек пишутся под одним write-lock: id, переиспользованный
        // между проверкой и вставкой, не получит чужой чек.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if !owned_row_on(&mut *tx, "payments", payment_id, owner).await? {
            bail!("счёт вне кабинета: {payment_id}");
        }
        let receipt = sqlx::query_as::<_, PaymentReceipt>(
            "INSERT INTO payment_receipts
                (owner_id, payment_id, path, filename, mime, size, uploader_role, uploader_id, created_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             RETURNING id, payment_id, path, filename, mime, size, uploader_role, uploader_id, created_at",
        )
        .bind(owner)
        .bind(payment_id)
        .bind(path)
        .bind(filename)
        .bind(mime)
        .bind(size)
        .bind(uploader_role)
        .bind(uploader_id)
        .bind(now.trunc_subsecs(0))
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(receipt)
    }

    /// Чеки счёта, новые сверху (id DESC); чужие чеки не видны, как и чеки,
    /// чей счёт принадлежит другому кабинету.
    pub async fn receipts_for_payment(&self, payment_id: i64) -> Result<Vec<PaymentReceipt>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT r.id, r.payment_id, r.path, r.filename, r.mime, r.size, r.uploader_role,
                    r.uploader_id, r.created_at
             FROM payment_receipts r
             JOIN payments p ON p.id = r.payment_id AND p.owner_id IS r.owner_id
             WHERE r.payment_id = ? AND (r.{}) ORDER BY r.id DESC",
            people_filter(owner)
        );
        let mut query =
            sqlx::query_as::<_, PaymentReceipt>(sqlx::AssertSqlSafe(sql)).bind(payment_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let receipts = query.fetch_all(&self.pool).await?;
        Ok(receipts)
    }

    /// Чек по id; None — нет, чужой или с чужим счётом.
    pub async fn receipt_by_id(&self, id: i64) -> Result<Option<PaymentReceipt>> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT r.id, r.payment_id, r.path, r.filename, r.mime, r.size, r.uploader_role,
                    r.uploader_id, r.created_at
             FROM payment_receipts r
             JOIN payments p ON p.id = r.payment_id AND p.owner_id IS r.owner_id
             WHERE r.id = ? AND (r.{})",
            people_filter(owner)
        );
        let mut query = sqlx::query_as::<_, PaymentReceipt>(sqlx::AssertSqlSafe(sql)).bind(id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let receipt = query.fetch_optional(&self.pool).await?;
        Ok(receipt)
    }

    /// Число чеков счёта; 0, если чеков нет, они чужие или счёт чужой.
    pub async fn receipt_count(&self, payment_id: i64) -> Result<i64> {
        let owner = self.people_owner().await?;
        let sql = format!(
            "SELECT COUNT(*) FROM payment_receipts r
             JOIN payments p ON p.id = r.payment_id AND p.owner_id IS r.owner_id
             WHERE r.payment_id = ? AND (r.{})",
            people_filter(owner)
        );
        let mut query = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql)).bind(payment_id);
        if let Some(owner) = owner {
            query = query.bind(owner);
        }
        let count = query.fetch_one(&self.pool).await?;
        Ok(count)
    }
}

/// Назначения с названием теста, именем ученика и последней сдачей.
/// Последняя сдача — с наибольшим id: повторные сдачи идут по возрастанию.
/// Тест, ученик, урок и сдача читаются только вместе с тем же владельцем;
/// вызывающий добавляет свой `WHERE`.
fn assignment_info_sql(tail: &str) -> String {
    format!(
        "SELECT a.id, a.test_id, a.student_id, a.lesson_id, t.title, s.name AS student_name,
                t.allow_retakes, t.pausable, l.starts_at AS lesson_start, a.created_at,
                sub.status, sub.auto_score, sub.auto_total, sub.grade, sub.comment, sub.submitted_at
         FROM test_assignments a
         JOIN tests t ON t.id = a.test_id AND t.owner_id IS a.owner_id
         JOIN students s ON s.id = a.student_id AND s.owner_id IS a.owner_id
         LEFT JOIN lessons l ON l.id = a.lesson_id AND l.owner_id IS a.owner_id
         LEFT JOIN test_submissions sub ON sub.id = (
             SELECT MAX(id) FROM test_submissions
             WHERE assignment_id = a.id AND test_submissions.owner_id IS a.owner_id) {tail}"
    )
}

async fn assignment_infos(
    pool: &SqlitePool,
    condition: &str,
    id: i64,
    owner: Option<i64>,
) -> Result<Vec<AssignmentInfo>> {
    // Условие — внутренний литерал («a.test_id = ?» или «a.lesson_id = ?»),
    // данные только через `?`, поэтому динамическая строка безопасна.
    let sql = format!(
        "{} WHERE {condition} AND (a.{}) ORDER BY a.id",
        assignment_info_sql(""),
        people_filter(owner)
    );
    let mut query = sqlx::query_as::<_, AssignmentInfo>(sqlx::AssertSqlSafe(sql)).bind(id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    let rows = query.fetch_all(pool).await?;
    Ok(rows)
}

/// Отзыв доступа: сессии и одноразовые ссылки входа пользователя; для любого executor.
async fn revoke_web_access<E>(executor: &mut E, user_id: i64) -> Result<()>
where
    E: ?Sized,
    for<'a> &'a mut E: Executor<'a, Database = Sqlite>,
{
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *executor)
        .await?;
    sqlx::query("DELETE FROM web_logins WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *executor)
        .await?;
    Ok(())
}

/// Отзыв доступа одного кабинета. Сессии и ссылки входа, выданные этому кабинету,
/// удаляются всегда. Прежние строки без кабинета (`tutor_id IS NULL`) удаляются,
/// только если после деактивации тот же резолвер, что у сессии, не ведёт их в
/// другой кабинет: иначе отзыв задел бы соседний кабинет. База без кабинетов
/// остаётся в прежнем режиме: все строки принадлежат ей.
async fn revoke_workspace_access(
    conn: &mut SqliteConnection,
    user_id: i64,
    owner: Option<i64>,
) -> Result<()> {
    let Some(owner) = owner else {
        return revoke_web_access(conn, user_id).await;
    };
    sqlx::query("DELETE FROM sessions WHERE user_id = ? AND tutor_id = ?")
        .bind(user_id)
        .bind(owner)
        .execute(&mut *conn)
        .await?;
    sqlx::query("DELETE FROM web_logins WHERE user_id = ? AND tutor_id = ?")
        .bind(user_id)
        .bind(owner)
        .execute(&mut *conn)
        .await?;
    let other = active_tutor_on(conn, user_id).await?;
    if other.is_none() || other == Some(owner) {
        sqlx::query("DELETE FROM sessions WHERE user_id = ? AND tutor_id IS NULL")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
        sqlx::query("DELETE FROM web_logins WHERE user_id = ? AND tutor_id IS NULL")
            .bind(user_id)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// Есть ли у пользователя доступ к кабинету, отличному от `owner`: строка ученика
/// или родителя в любом состоянии (неактивную могут включить снова) либо
/// собственный кабинет. `None` — база без кабинетов, другого доступа нет.
async fn other_tutor_access_on(
    conn: &mut SqliteConnection,
    user_id: i64,
    owner: Option<i64>,
) -> Result<bool> {
    let Some(owner) = owner else {
        return Ok(false);
    };
    let other: i64 = sqlx::query_scalar(
        "SELECT EXISTS(
            SELECT 1 FROM students WHERE user_id = ? AND owner_id IS NOT ?
            UNION ALL
            SELECT 1 FROM parents WHERE user_id = ? AND owner_id IS NOT ?
            UNION ALL
            SELECT 1 FROM tutors WHERE id = ? AND id <> ?
        )",
    )
    .bind(user_id)
    .bind(owner)
    .bind(user_id)
    .bind(owner)
    .bind(user_id)
    .bind(owner)
    .fetch_one(&mut *conn)
    .await?;
    Ok(other != 0)
}

/// `Db::update_payment` для любого executor: и пула, и открытой транзакции.
/// `owner` — уже разрешённый кабинет; чужая строка не меняется.
async fn update_payment<'e, E>(
    executor: E,
    owner: Option<i64>,
    id: i64,
    patch: &PaymentPatch,
    now: DateTime<Utc>,
) -> Result<Option<Payment>>
where
    E: Executor<'e, Database = Sqlite>,
{
    // В CASE сравнивается СТАРОЕ значение paid: SQLite вычисляет правые части
    // SET по строке до обновления, поэтому порядок присваиваний не важен.
    let sql = format!(
        "UPDATE payments SET
            paid_at = CASE
                WHEN ? = 1 AND paid = 0 THEN ?
                WHEN ? = 0 THEN NULL
                ELSE paid_at
            END,
            paid = COALESCE(?, paid),
            amount = COALESCE(?, amount),
            due = COALESCE(?, due),
            lessons = COALESCE(?, lessons)
         WHERE id = ? AND ({})
         RETURNING id, student_id, series_id, lesson_id, lessons, amount, due, paid, paid_at, created_at",
        people_filter(owner)
    );
    let mut query = sqlx::query_as::<_, Payment>(sqlx::AssertSqlSafe(sql))
        .bind(patch.paid)
        .bind(now.trunc_subsecs(0))
        .bind(patch.paid)
        .bind(patch.paid)
        .bind(patch.amount)
        .bind(patch.due)
        .bind(patch.lessons)
        .bind(id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    let payment = query.fetch_optional(executor).await?;
    Ok(payment)
}

/// `Db::insert_consumption` для уже открытого соединения и транзакции.
/// Владельца разрешает метод; здесь только проверки и запись. Контракт bool —
/// в доке метода; занятая чужим кабинетом пара — ошибка, не `false`.
async fn insert_consumption(
    conn: &mut SqliteConnection,
    owner: Option<i64>,
    payment_id: i64,
    lesson_id: Option<i64>,
    student_id: i64,
    delta: i64,
    reason: ConsumptionReason,
    now: DateTime<Utc>,
) -> Result<bool> {
    if !owned_row_on(&mut *conn, "payments", payment_id, owner).await? {
        bail!("счёт вне кабинета: {payment_id}");
    }
    if !owned_row_on(&mut *conn, "students", student_id, owner).await? {
        bail!("ученик вне кабинета: {student_id}");
    }
    if let Some(lesson_id) = lesson_id {
        if !owned_row_on(&mut *conn, "lessons", lesson_id, owner).await? {
            bail!("урок вне кабинета: {lesson_id}");
        }
    }
    let result = sqlx::query(
        "INSERT OR IGNORE INTO payment_consumptions
            (owner_id, payment_id, lesson_id, student_id, delta, reason, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(owner)
    .bind(payment_id)
    .bind(lesson_id)
    .bind(student_id)
    .bind(delta)
    .bind(reason)
    .bind(now.trunc_subsecs(0))
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() > 0 {
        return Ok(true);
    }
    // OR IGNORE молчит и о UNIQUE-паре, и о нарушении CHECK. Ручная строка
    // (урок NULL) с UNIQUE не сталкивается: false — прежний контракт.
    let Some(lesson_id) = lesson_id else {
        return Ok(false);
    };
    let occupied: Option<Option<i64>> =
        sqlx::query_scalar("SELECT owner_id FROM payment_consumptions WHERE lesson_id = ? AND student_id = ?")
            .bind(lesson_id)
            .bind(student_id)
            .fetch_optional(&mut *conn)
            .await?;
    match occupied {
        // Пару отверг CHECK, строки нет: прежний контракт.
        None => Ok(false),
        Some(row_owner) => {
            if row_owner == owner {
                Ok(false)
            } else {
                bail!(
                    "списание принадлежит другому кабинету: урок {lesson_id}, ученик {student_id}"
                );
            }
        }
    }
}

/// Таблица и id строки, к которой относится ссылка на доску.
fn board_table(who: Who) -> (&'static str, i64) {
    match who {
        Who::Student(id) => ("students", id),
        Who::Group(id) => ("groups", id),
    }
}

/// Условие владельца строки роли: свой кабинет видит свои строки, а строку без
/// владельца — только пока кабинет в базе единственный и активный (переходное
/// правило `sole_active_tutor`). Два `?` — id кабинета.
const ROLE_OWNER_FILTER: &str = "owner_id = ? OR (owner_id IS NULL \
     AND (SELECT COUNT(*) FROM tutors) = 1 \
     AND EXISTS (SELECT 1 FROM tutors WHERE id = ? AND status = 'active'))";

/// Условие владельца людей (`students`, `parents`, `groups`): строго свой
/// кабинет. Один `?` — id кабинета; для `PEOPLE_LEGACY_FILTER` привязок нет.
const PEOPLE_OWNER_FILTER: &str = "owner_id = ?";

/// Условие прежних строк: база без кабинетов (переходный режим тестов и
/// старых записей). Привязок нет.
const PEOPLE_LEGACY_FILTER: &str = "owner_id IS NULL";

/// Условие владельца людей для SQL: `?` для кабинета или ничего для прежних строк.
fn people_filter(owner: Option<i64>) -> &'static str {
    match owner {
        Some(_) => PEOPLE_OWNER_FILTER,
        None => PEOPLE_LEGACY_FILTER,
    }
}

/// Есть ли строка `id` таблицы `table` в области `owner`. Имя таблицы приходит
/// только закрытым литералом из места вызова; владельца уже разрешил
/// `people_owner()`. Возвращает `false` для чужой строки и для отсутствующей.
/// В открытой транзакции передаётся `&mut *tx`, чтобы она осталась пригодной.
async fn owned_row_on<'e, E>(
    executor: E,
    table: &'static str,
    id: i64,
    owner: Option<i64>,
) -> Result<bool>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "SELECT 1 FROM {table} WHERE id = ? AND ({})",
        people_filter(owner)
    );
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    Ok(query.fetch_optional(executor).await?.is_some())
}

/// Случайная метка строки назначения: 16 hex-цифр. `id` переиспользуется
/// после удаления, метка — нет.
fn new_attempt_token() -> String {
    format!("{:016x}", rand::random::<u64>())
}

/// Полная строка назначения в области владельца внутри открытой транзакции.
async fn assignment_row_on<'e, E>(
    executor: E,
    id: i64,
    filter: &str,
    owner: Option<i64>,
) -> Result<Option<TestAssignment>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "SELECT id, test_id, student_id, lesson_id, json, answers, created_at,
                draft, paused_at, attempt_version, attempt_token
         FROM test_assignments WHERE id = ? AND ({filter})"
    );
    let mut query = sqlx::query_as::<_, TestAssignment>(sqlx::AssertSqlSafe(sql)).bind(id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    Ok(query.fetch_optional(executor).await?)
}

/// Полная строка назначения в области владельца, принадлежащая указанному
/// ученику. Чужое и исчезнувшее назначение одинаково отсутствуют; проверка
/// входит в ту же транзакцию, что и запись.
async fn student_assignment_on<'e, E>(
    executor: E,
    id: i64,
    student_id: i64,
    filter: &str,
    owner: Option<i64>,
) -> Result<Option<TestAssignment>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "SELECT id, test_id, student_id, lesson_id, json, answers, created_at,
                draft, paused_at, attempt_version, attempt_token
         FROM test_assignments WHERE id = ? AND student_id = ? AND ({filter})"
    );
    let mut query = sqlx::query_as::<_, TestAssignment>(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(student_id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    Ok(query.fetch_optional(executor).await?)
}

/// Последняя сдача назначения целиком в открытой транзакции.
async fn latest_submission_on<'e, E>(
    executor: E,
    assignment_id: i64,
    filter: &str,
    owner: Option<i64>,
) -> Result<Option<TestSubmission>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "SELECT id, assignment_id, answers, auto_score, auto_total, grade, comment,
                status, submitted_at, reviewed_at
         FROM test_submissions
         WHERE assignment_id = ? AND ({filter}) ORDER BY id DESC LIMIT 1"
    );
    let mut query = sqlx::query_as::<_, TestSubmission>(sqlx::AssertSqlSafe(sql))
        .bind(assignment_id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    Ok(query.fetch_optional(executor).await?)
}

/// Статус последней сдачи назначения в открытой транзакции.
async fn latest_status_on<'e, E>(
    executor: E,
    assignment_id: i64,
    filter: &str,
    owner: Option<i64>,
) -> Result<Option<SubmissionStatus>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let sql = format!(
        "SELECT status FROM test_submissions
         WHERE assignment_id = ? AND ({filter}) ORDER BY id DESC LIMIT 1"
    );
    let mut query =
        sqlx::query_scalar::<_, SubmissionStatus>(sqlx::AssertSqlSafe(sql)).bind(assignment_id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    Ok(query.fetch_optional(executor).await?)
}

/// Почему попытка закрыта; `None` — сдавать или продолжать можно.
fn attempt_refusal(
    allow_retakes: bool,
    latest: Option<SubmissionStatus>,
) -> Option<AttemptRefusal> {
    match latest {
        None => None,
        Some(_) if !allow_retakes => Some(AttemptRefusal::Closed),
        Some(SubmissionStatus::Reviewed) => Some(AttemptRefusal::Reviewed),
        Some(_) => None,
    }
}

/// Вставка сдачи: одна SQL для обычной записи и для сдачи с проверкой версии.
/// Вызывающий уже проверил назначение и держит write-lock.
async fn insert_submission_on<'e, E>(
    executor: E,
    owner: Option<i64>,
    assignment_id: i64,
    answers: &str,
    auto_score: Option<i64>,
    auto_total: Option<i64>,
    now: DateTime<Utc>,
) -> Result<TestSubmission>
where
    E: Executor<'e, Database = Sqlite>,
{
    let submission = sqlx::query_as::<_, TestSubmission>(
        "INSERT INTO test_submissions
             (owner_id, assignment_id, answers, auto_score, auto_total, status, submitted_at)
         VALUES (?, ?, ?, ?, ?, 'submitted', ?)
         RETURNING id, assignment_id, answers, auto_score, auto_total, grade, comment,
                   status, submitted_at, reviewed_at",
    )
    .bind(owner)
    .bind(assignment_id)
    .bind(answers)
    .bind(auto_score)
    .bind(auto_total)
    .bind(now)
    .fetch_one(executor)
    .await?;
    Ok(submission)
}

/// Вставка файла ответа: одна SQL для сырого тестового пути и для загрузки
/// с атомарной проверкой попытки. Вызывающий держит write-lock.
async fn insert_upload_on<'e, E>(
    executor: E,
    owner: Option<i64>,
    assignment_id: i64,
    question: &str,
    filename: &str,
    mime: &str,
    size: i64,
    path: &str,
    now: DateTime<Utc>,
) -> Result<TestUpload>
where
    E: Executor<'e, Database = Sqlite>,
{
    let upload = sqlx::query_as::<_, TestUpload>(
        "INSERT INTO test_uploads
             (owner_id, assignment_id, question, filename, mime, size, path, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         RETURNING id, assignment_id, question, filename, mime, size, path, created_at",
    )
    .bind(owner)
    .bind(assignment_id)
    .bind(question)
    .bind(filename)
    .bind(mime)
    .bind(size)
    .bind(path)
    .bind(now)
    .fetch_one(executor)
    .await?;
    Ok(upload)
}

/// Переходное правило для строк без владельца: кабинет угадывается, только если
/// в базе ровно один кабинет и он активен. Приостановленный единственный — не он.
fn sole_active_tutor(tutors: &[(i64, TutorStatus)]) -> Option<i64> {
    match tutors {
        [(id, status)] if *status == TutorStatus::Active => Some(*id),
        _ => None,
    }
}

/// Кабинет строки приглашения в уже открытой транзакции вызывающего.
/// Сохранённый `owner_id` — авторитет, но только для активного кабинета;
/// приостановленный не обслуживается. Прежняя строка без владельца достаётся
/// единственному активному кабинету базы (та же переходная политика, что в
/// `invite_scope`), а база без кабинетов остаётся прежним режимом без области,
/// то есть `Some(None)`. `None` — кабинет неразличим: приглашение не принимается.
async fn invite_owner_on(
    conn: &mut SqliteConnection,
    stored: Option<i64>,
) -> Result<Option<Option<i64>>> {
    let tutors: Vec<(i64, TutorStatus)> =
        sqlx::query_as("SELECT id, status FROM tutors ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;
    match stored {
        Some(owner) => Ok(tutors
            .iter()
            .any(|(id, status)| *id == owner && *status == TutorStatus::Active)
            .then_some(Some(owner))),
        None if tutors.is_empty() => Ok(Some(None)),
        None => Ok(sole_active_tutor(&tutors).map(Some)),
    }
}

/// Кабинет, в котором пользователь состоит ровно один раз; `None` — членств
/// нет, они не имеют владельца (база без кабинетов) или их больше одного.
/// Любая активность строки учитывается: неактивная строка остаётся
/// происхождением пароля и после деактивации. Нужен глобальному слиянию
/// web-аккаунта с Telegram, чтобы сессия одного кабинета не переносила
/// членства другого. Читает соединение вызывающего, чтобы проверка выдачи
/// ссылки видела то же состояние, в котором пишется строка.
async fn unique_membership_tutor(
    conn: &mut SqliteConnection,
    user_id: i64,
) -> Result<Option<i64>> {
    let owner = sqlx::query_scalar(
        "SELECT CASE WHEN COUNT(DISTINCT owner_id) = 1 THEN MIN(owner_id) END
         FROM (
             SELECT owner_id FROM students WHERE user_id = ?
             UNION
             SELECT owner_id FROM parents WHERE user_id = ?
         )",
    )
    .bind(user_id)
    .bind(user_id)
    .fetch_one(conn)
    .await?;
    Ok(owner)
}

/// Обслуживает ли активный кабинет `tutor` пользователя `user_id`: он сам
/// репетитор или его активный участник. Одно правило для проверки сессии
/// (`session_viewer`) и её выдачи (`create_tutor_session`).
async fn served_tutor_on(
    conn: &mut SqliteConnection,
    tutor: i64,
    user_id: i64,
) -> Result<bool> {
    let status: Option<TutorStatus> = sqlx::query_scalar("SELECT status FROM tutors WHERE id = ?")
        .bind(tutor)
        .fetch_optional(&mut *conn)
        .await?;
    if status != Some(TutorStatus::Active) {
        return Ok(false);
    }
    // `tutors_of_user_on` не включает собственный кабинет пользователя.
    Ok(user_id == tutor || tutors_of_user_on(&mut *conn, user_id).await?.contains(&tutor))
}

/// Правило 5 в уже открытой транзакции вызывающего; выведенный выбор не
/// записывается. Свой кабинет проверяется первым, затем сохранённый
/// `active_tutor_id`, затем членства — по одному снимку базы.
async fn active_tutor_on(conn: &mut SqliteConnection, user_id: i64) -> Result<Option<i64>> {
    // Свой кабинет проверяется первым и целиком в этом же снимке.
    let own: Option<TutorStatus> = sqlx::query_scalar("SELECT status FROM tutors WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(status) = own {
        return Ok((status == TutorStatus::Active).then_some(user_id));
    }

    let role: Option<UserRole> =
        sqlx::query_as("SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
    let Some(role) = role else {
        return Ok(None);
    };
    // Старая пара «ученик + родитель»: сохранённый кабинет важнее членств,
    // но приостановленный не обслуживается.
    if role.legacy_ambiguous {
        if let Some(stored) = role.active_tutor_id {
            let status: Option<TutorStatus> =
                sqlx::query_scalar("SELECT status FROM tutors WHERE id = ?")
                    .bind(stored)
                    .fetch_optional(&mut *conn)
                    .await?;
            if status == Some(TutorStatus::Active) {
                return Ok(Some(stored));
            }
        }
    }
    if role.role == Some(AccountRole::Tutor) {
        return Ok(None);
    }
    let memberships = tutors_of_user_on(&mut *conn, user_id).await?;
    if let Some(stored) = role.active_tutor_id {
        if memberships.contains(&stored) {
            return Ok(Some(stored));
        }
    }
    Ok(memberships.first().copied())
}

/// Правило 5 для сессии без сохранённого кабинета. Общая личность (строки
/// ученика/родителя более чем в одном кабинете, любая активность — как в
/// миграции 9 и привязке Telegram) не имеет доказанного выбора в сессии:
/// прежняя строка без кабинета не должна переезжать к случайному владельцу,
/// в том числе если членство появилось уже после миграции. Кабинет из
/// правила 5 принимается, только если совпал с единственным владельцем
/// членств: сохранённый `active_tutor_id` старой неоднозначной пары без
/// членства выбор в сессии не доказывает. Свой кабинет репетитора
/// детерминирован и сохраняется; строки без владельца (старые данные)
/// достаются единственному активному кабинету — та же переходная политика,
/// что в `accept_telegram_link`.
async fn unbound_tutor_on(conn: &mut SqliteConnection, user_id: i64) -> Result<Option<i64>> {
    let tutor = active_tutor_on(&mut *conn, user_id).await?;
    if tutor == Some(user_id) {
        return Ok(tutor);
    }
    let Some(tutor) = tutor else {
        return Ok(None);
    };
    let (rows, owners, owner): (i64, i64, Option<i64>) = sqlx::query_as(
        "SELECT COUNT(*), COUNT(DISTINCT owner_id), MIN(owner_id) FROM (
             SELECT owner_id FROM students WHERE user_id = ?
             UNION ALL
             SELECT owner_id FROM parents WHERE user_id = ?
         )",
    )
    .bind(user_id)
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    if owners == 1 {
        return Ok((owner == Some(tutor)).then_some(tutor));
    }
    if owners > 1 || rows == 0 {
        return Ok(None);
    }
    let tutors: Vec<(i64, TutorStatus)> =
        sqlx::query_as("SELECT id, status FROM tutors ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;
    Ok(sole_active_tutor(&tutors).filter(|sole| *sole == tutor))
}

/// `tutors_of_user` для произвольного соединения: список кабинетов и членства
/// читаются одним вызовом в уже открытой транзакции вызывающего.
async fn tutors_of_user_on(conn: &mut SqliteConnection, user_id: i64) -> Result<Vec<i64>> {
    let tutor_rows: Vec<(i64, TutorStatus)> =
        sqlx::query_as("SELECT id, status FROM tutors ORDER BY id")
            .fetch_all(&mut *conn)
            .await?;
    let active: Vec<i64> = tutor_rows
        .iter()
        .filter(|(_, status)| *status == TutorStatus::Active)
        .map(|(id, _)| *id)
        .collect();
    let sole = sole_active_tutor(&tutor_rows);
    let rows: Vec<(Option<i64>, i64, i64)> = sqlx::query_as(
        "SELECT owner_id, 0 AS kind, id FROM students
         WHERE user_id = ? AND active = 1
         UNION ALL
         SELECT owner_id, 1 AS kind, id FROM parents
         WHERE user_id = ? AND active = 1
         ORDER BY 2, 3",
    )
    .bind(user_id)
    .bind(user_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut tutors: Vec<i64> = Vec::new();
    for (owner, _, _) in rows {
        let Some(tutor) = owner.or(sole) else {
            continue;
        };
        if !active.contains(&tutor) || tutors.contains(&tutor) {
            continue;
        }
        tutors.push(tutor);
    }
    Ok(tutors)
}

/// Ученик вместе с владельцем строки: глобальное чтение привязки Telegram.
#[derive(sqlx::FromRow)]
struct StudentWithOwner {
    #[sqlx(flatten)]
    student: Student,
    owner_id: Option<i64>,
}

/// Родитель вместе с владельцем строки: глобальное чтение привязки Telegram.
#[derive(sqlx::FromRow)]
struct ParentWithOwner {
    #[sqlx(flatten)]
    parent: Parent,
    owner_id: Option<i64>,
}

/// Приглашение вместе с владельцем строки: кабинет принятия берётся из `invites`,
/// а не из дескриптора вызывающего.
#[derive(sqlx::FromRow)]
struct InviteWithOwner {
    #[sqlx(flatten)]
    invite: Invite,
    owner_id: Option<i64>,
}

/// Записи роли пользователя в одном кабинете для уже открытой транзакции
/// вызывающего. Строка без владельца видна, только пока кабинет в базе
/// единственный и активен (`ROLE_OWNER_FILTER`). Приоритет ученика над
/// родителем применяет `Role::from_records`, поэтому читаются обе строки.
async fn role_records_on(
    conn: &mut SqliteConnection,
    tutor: i64,
    user_id: i64,
) -> Result<(Option<Student>, Option<Parent>)> {
    // Таблица и условие — литералы этого модуля; `?` — значения ниже.
    let student = sqlx::query_as::<_, Student>(sqlx::AssertSqlSafe(format!(
        "SELECT id, user_id, name, note, active, price, lesson_minutes,
                payment_mode_individual, payment_mode_group, payment_reminder_recipient
         FROM students WHERE user_id = ? AND ({ROLE_OWNER_FILTER})"
    )))
    .bind(user_id)
    .bind(tutor)
    .bind(tutor)
    .fetch_optional(&mut *conn)
    .await?;
    let parent = sqlx::query_as::<_, Parent>(sqlx::AssertSqlSafe(format!(
        "SELECT id, user_id, name, active FROM parents
         WHERE user_id = ? AND ({ROLE_OWNER_FILTER})"
    )))
    .bind(user_id)
    .bind(tutor)
    .bind(tutor)
    .fetch_optional(&mut *conn)
    .await?;
    Ok((student, parent))
}

/// Активная запись участника в этом кабинете уже открытой транзакцией: такому
/// пользователю чужое приглашение не выдаётся, а сама ссылка остаётся
/// неиспользованной. Членство в другом кабинете не мешает: один пользователь
/// может быть учеником нескольких репетиторов. Повтор своей ссылки эту проверку
/// пропускает.
async fn active_member_refusal(
    conn: &mut SqliteConnection,
    user_id: i64,
    owner: Option<i64>,
) -> Result<Option<InviteError>> {
    if student_by_user_id_on(&mut *conn, user_id, owner)
        .await?
        .is_some_and(|student| student.active)
    {
        return Ok(Some(InviteError::AlreadyStudent));
    }
    if parent_by_user_id_on(&mut *conn, user_id, owner)
        .await?
        .is_some_and(|parent| parent.active)
    {
        return Ok(Some(InviteError::AlreadyParent));
    }
    Ok(None)
}

/// Проверяет и записывает активный кабинет в уже открытой транзакции: кабинет
/// должен существовать, быть активным, а пользователь — иметь строку.
async fn set_active_tutor_on(
    conn: &mut SqliteConnection,
    user_id: i64,
    tutor_id: i64,
) -> Result<()> {
    let updated = sqlx::query(
        "UPDATE users SET active_tutor_id = ?
         WHERE id = ? AND EXISTS (
             SELECT 1 FROM tutors WHERE id = ? AND status = 'active'
         )",
    )
    .bind(tutor_id)
    .bind(user_id)
    .bind(tutor_id)
    .execute(&mut *conn)
    .await?;
    if updated.rows_affected() == 0 {
        bail!(
            "нельзя выбрать кабинет {tutor_id} для пользователя {user_id}: \
             кабинет не активен или пользователь не найден"
        );
    }
    Ok(())
}

/// Проверяет и записывает роль `user_id`: первая роль записывается, та же
/// допускается, другая роль или старая неоднозначная пара — отказ. Вызывается
/// внутри транзакции пути создания; отказ не является сбоем базы.
async fn ensure_role(
    conn: &mut SqliteConnection,
    user_id: i64,
    role: AccountRole,
) -> Result<Result<(), RoleConflict>> {
    let written = sqlx::query(
        "UPDATE users SET role = ?
         WHERE id = ? AND legacy_ambiguous = 0 AND (role IS NULL OR role = ?)",
    )
    .bind(role)
    .bind(user_id)
    .bind(role)
    .execute(&mut *conn)
    .await?;
    if written.rows_affected() == 1 {
        return Ok(Ok(()));
    }
    let row: Option<(Option<AccountRole>, bool)> =
        sqlx::query_as("SELECT role, legacy_ambiguous FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&mut *conn)
            .await?;
    match row {
        None => bail!("пользователь {user_id} не найден"),
        Some((_, true)) => Ok(Err(RoleConflict::LegacyAmbiguous)),
        Some((Some(current), false)) => Ok(Err(RoleConflict::Existing(current))),
        // Строка есть, роль свободна, но UPDATE её не задел — такого состояния
        // быть не должно; молча выдать вторую роль нельзя.
        Some((None, false)) => {
            bail!("не удалось записать роль {role:?} пользователю {user_id}")
        }
    }
}

/// Отказ `ensure_role` — ошибка пути создания с текстом `role_conflict`;
/// приглашение при этом откатывается вместе с транзакцией.
async fn ensure_role_or_fail(
    conn: &mut SqliteConnection,
    user_id: i64,
    role: AccountRole,
) -> Result<()> {
    match ensure_role(conn, user_id, role).await? {
        Ok(()) => Ok(()),
        Err(conflict) => Err(anyhow::Error::new(conflict)),
    }
}

/// `Db::add_student` для любого executor: и пула, и открытой транзакции.
/// `owner` — кабинет создателя: строка получает его только при вставке, а
/// конфликт разрешается по ключу строки: повтор внутри одного кабинета
/// реактивирует его строку и владельца не меняет, а повтор из другого кабинета
/// вставляет отдельную строку (ключ `UNIQUE (owner_id, user_id)`).
async fn add_student<'e, E>(
    executor: E,
    user_id: i64,
    name: &str,
    note: Option<&str>,
    owner: Option<i64>,
) -> Result<Student>
where
    E: Executor<'e, Database = Sqlite>,
{
    let student = sqlx::query_as::<_, Student>(
        "INSERT INTO students (user_id, name, note, owner_id) VALUES (?, ?, ?, ?)
         ON CONFLICT DO UPDATE
             SET name = excluded.name,
                 note = COALESCE(excluded.note, students.note),
                 active = 1
         RETURNING id, user_id, name, note, active, price, lesson_minutes,
                   payment_mode_individual, payment_mode_group, payment_reminder_recipient",
    )
    .bind(user_id)
    .bind(name)
    .bind(note)
    .bind(owner)
    .fetch_one(executor)
    .await?;
    Ok(student)
}

/// Upsert родителя для любого executor: и пула, и открытой транзакции.
/// `owner` — кабинет создателя, как в `add_student`: повтор внутри одного
/// кабинета реактивирует строку с тем же id и новым именем, `created_at` и
/// владелец сохраняются, а повтор из другого кабинета вставляет отдельную строку.
async fn add_parent<'e, E>(
    executor: E,
    user_id: i64,
    name: &str,
    now: DateTime<Utc>,
    owner: Option<i64>,
) -> Result<Parent>
where
    E: Executor<'e, Database = Sqlite>,
{
    let parent = sqlx::query_as::<_, Parent>(
        "INSERT INTO parents (user_id, name, created_at, owner_id) VALUES (?, ?, ?, ?)
         ON CONFLICT DO UPDATE
             SET name = excluded.name,
                 active = 1
         RETURNING id, user_id, name, active",
    )
    .bind(user_id)
    .bind(name)
    .bind(now.trunc_subsecs(0))
    .bind(owner)
    .fetch_one(executor)
    .await?;
    Ok(parent)
}

/// Ученик по id пользователя, активный или нет, в кабинете `owner`; `None` —
/// строка без владельца (база без кабинетов). Для любого executor.
async fn student_by_user_id_on<'e, E>(
    executor: E,
    user_id: i64,
    owner: Option<i64>,
) -> Result<Option<Student>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let filter = people_filter(owner);
    let mut query = sqlx::query_as::<_, Student>(sqlx::AssertSqlSafe(format!(
        "SELECT id, user_id, name, note, active, price, lesson_minutes,
                payment_mode_individual, payment_mode_group, payment_reminder_recipient
         FROM students WHERE user_id = ? AND ({filter})"
    )))
    .bind(user_id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    let student = query.fetch_optional(executor).await?;
    Ok(student)
}

/// Родитель по id пользователя, активный или нет, в кабинете `owner`; `None` —
/// строка без владельца (база без кабинетов). Для любого executor.
async fn parent_by_user_id_on<'e, E>(
    executor: E,
    user_id: i64,
    owner: Option<i64>,
) -> Result<Option<Parent>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let filter = people_filter(owner);
    let mut query = sqlx::query_as::<_, Parent>(sqlx::AssertSqlSafe(format!(
        "SELECT id, user_id, name, active FROM parents WHERE user_id = ? AND ({filter})"
    )))
    .bind(user_id);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    let parent = query.fetch_optional(executor).await?;
    Ok(parent)
}

/// `busy_lessons` без id.
async fn busy_intervals<'e, E>(
    executor: E,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    owner: Option<i64>,
) -> Result<Vec<UtcInterval>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let busy = busy_lessons(executor, from, to, owner).await?;
    Ok(busy.into_iter().map(|b| b.time).collect())
}

/// Условие то же, что в `Interval::overlaps`: `start < to AND from < end`.
///
/// Время хранится текстом RFC 3339 в UTC, и SQL сравнивает строки посимвольно.
/// Это совпадает с хронологическим порядком, пока у всех значений один формат,
/// поэтому в базу не должно попадать время с долями секунды (см. `Config::now`).
///
/// Принимает любой executor: и пул, и открытую транзакцию.
async fn busy_lessons<'e, E>(
    executor: E,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    owner: Option<i64>,
) -> Result<Vec<BusyLesson>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let filter = people_filter(owner);
    let mut query = sqlx::query_as::<_, (i64, DateTime<Utc>, DateTime<Utc>)>(
        sqlx::AssertSqlSafe(format!(
            "SELECT id, starts_at, ends_at FROM lessons
             WHERE status = 'active' AND starts_at < ? AND ? < ends_at
               AND ({filter})
             ORDER BY starts_at"
        )),
    )
    .bind(to)
    .bind(from);
    if let Some(owner) = owner {
        query = query.bind(owner);
    }
    let rows = query.fetch_all(executor).await?;
    Ok(rows
        .into_iter()
        .map(|(lesson_id, start, end)| BusyLesson {
            lesson_id,
            time: Interval::new(start, end),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::SubmissionStatus;
    use chrono::{SubsecRound, TimeDelta};

    fn user(id: i64, username: Option<&str>, name: &str) -> User {
        User {
            id,
            username: username.map(str::to_string),
            name: name.to_string(),
        }
    }

    /// Свежая база для тестов входа без Telegram.
    async fn open_web(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-web-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    #[tokio::test]
    async fn users_survive_restart_and_get_updated() {
        let path = std::env::temp_dir().join(format!("bot-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());

        // Первый запуск: файл создаётся, два разных аккаунта пишут боту.
        let db = Db::connect(&url).await.unwrap();
        assert!(path.exists());
        db.upsert_user(&user(1, Some("ivan"), "Иван"))
            .await
            .unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();
        drop(db);

        // Перезапуск: список на месте, миграция повторно не ломается.
        let db = Db::connect(&url).await.unwrap();
        let names: Vec<_> = db
            .users()
            .await
            .unwrap()
            .into_iter()
            .map(|u| u.name)
            .collect();
        assert_eq!(names, ["Иван", "Мария"]);

        // Смена имени и username: запись обновляется, а не дублируется.
        db.upsert_user(&user(1, None, "Иван Петров")).await.unwrap();
        let users = db.users().await.unwrap();
        assert_eq!(users.len(), 2);
        assert_eq!(users[0].name, "Иван Петров");
        assert_eq!(users[0].username, None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn user_timezone_defaults_to_none_and_roundtrips() {
        let (db, path) = open_web("user-timezone").await;
        db.upsert_user(&user(1, Some("ivan"), "Иван"))
            .await
            .unwrap();

        // Нет значения в колонке и нет строки — оба случая дают None без ошибки.
        assert_eq!(db.user_timezone(1).await.unwrap(), None);
        assert_eq!(db.user_timezone(999).await.unwrap(), None);

        // Запись, чтение и обновление (не вторая строка).
        db.set_user_timezone(1, "Asia/Vladivostok").await.unwrap();
        assert_eq!(
            db.user_timezone(1).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );
        db.set_user_timezone(1, "Europe/Moscow").await.unwrap();
        assert_eq!(
            db.user_timezone(1).await.unwrap().as_deref(),
            Some("Europe/Moscow")
        );

        // Явный список колонок в FROM users по-прежнему отображается в User.
        let saved = db.user_by_id(1).await.unwrap().unwrap();
        assert_eq!(saved.name, "Иван");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn init_viewer_timezone_first_valid_wins() {
        let (db, path) = open_web("init-user-tz").await;
        db.upsert_user(&user(1, Some("ivan"), "Иван"))
            .await
            .unwrap();
        let student = db.add_student(1, "Иван", None).await.unwrap();
        let viewer = ViewerId::Student(student.id);

        // The first valid zone is stored and returned.
        assert_eq!(
            db.init_viewer_timezone(viewer, chrono_tz::Asia::Vladivostok)
                .await
                .unwrap(),
            Some(chrono_tz::Asia::Vladivostok)
        );
        assert_eq!(
            db.user_timezone(1).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );

        // A later request receives the stored winner instead of overwriting it.
        assert_eq!(
            db.init_viewer_timezone(viewer, chrono_tz::Europe::Moscow)
                .await
                .unwrap(),
            Some(chrono_tz::Asia::Vladivostok)
        );
        assert_eq!(
            db.user_timezone(1).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );

        // An unparseable stored value is replaced.
        db.set_user_timezone(1, "Марс").await.unwrap();
        assert_eq!(
            db.init_viewer_timezone(viewer, chrono_tz::Europe::Moscow)
                .await
                .unwrap(),
            Some(chrono_tz::Europe::Moscow)
        );
        assert_eq!(
            db.user_timezone(1).await.unwrap().as_deref(),
            Some("Europe/Moscow")
        );

        // A missing role record means nothing was stored.
        assert_eq!(
            db.init_viewer_timezone(ViewerId::Student(999), chrono_tz::UTC)
                .await
                .unwrap(),
            None
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn init_viewer_timezone_concurrent_same_winner() {
        let (db, path) = open_web("init-user-tz-race").await;
        db.upsert_user(&user(1, Some("ivan"), "Иван"))
            .await
            .unwrap();
        let student = db.add_student(1, "Иван", None).await.unwrap();
        let viewer = ViewerId::Student(student.id);

        let (first, second) = tokio::join!(
            db.init_viewer_timezone(viewer, chrono_tz::Asia::Vladivostok),
            db.init_viewer_timezone(viewer, chrono_tz::Europe::Moscow),
        );
        let first = first.unwrap().unwrap();
        let second = second.unwrap().unwrap();
        assert_eq!(first, second);
        assert_eq!(
            db.user_timezone(1).await.unwrap().as_deref(),
            Some(first.name())
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn students_soft_delete_and_reactivate() {
        let path =
            std::env::temp_dir().join(format!("bot-test-students-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        db.upsert_user(&user(1, Some("Ivan"), "Иван"))
            .await
            .unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();

        // Поиск по username: регистр и «@» не важны, неизвестный — None.
        assert_eq!(db.user_by_username("@ivan").await.unwrap().unwrap().id, 1);
        assert!(db.user_by_username("nobody").await.unwrap().is_none());

        let ivan = db
            .add_student(1, "Иван", Some("9 класс, алгебра"))
            .await
            .unwrap();
        assert!(ivan.active);
        db.add_student(2, "Мария", None).await.unwrap();

        // Повторное добавление активного: та же запись, новое имя, заметка цела.
        let again = db.add_student(1, "Ваня", None).await.unwrap();
        assert_eq!(again.id, ivan.id);
        assert_eq!(again.name, "Ваня");
        assert_eq!(again.note.as_deref(), Some("9 класс, алгебра"));

        assert!(
            db.update_student_note(ivan.id, Some("10 класс"))
                .await
                .unwrap()
        );
        assert!(!db.update_student_note(999, None).await.unwrap());

        // Деактивация: пропадает из списка, повторная — false.
        assert!(db.deactivate_student(ivan.user_id).await.unwrap());
        assert!(!db.deactivate_student(ivan.user_id).await.unwrap());
        let names: Vec<_> = db
            .active_students()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["Мария"]);

        // Возврат деактивированного: тот же id, активен, новое имя.
        let back = db.add_student(1, "Иван П.", None).await.unwrap();
        assert_eq!(back.id, ivan.id);
        assert!(back.active);
        assert_eq!(back.name, "Иван П.");
        assert_eq!(back.note.as_deref(), Some("10 класс"));
        assert_eq!(db.active_students().await.unwrap().len(), 2);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_price_set_clear_and_check() {
        let path =
            std::env::temp_dir().join(format!("bot-test-price-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();

        // Новая цена не задана: и в RETURNING, и при чтении.
        assert_eq!(ivan.price, None);
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, None);

        // Установка и чтение всеми способами.
        assert!(db.set_student_price(ivan.id, Some(1500)).await.unwrap());
        assert_eq!(
            db.student_by_id(ivan.id).await.unwrap().unwrap().price,
            Some(1500)
        );
        assert_eq!(
            db.student_by_user_id(1).await.unwrap().unwrap().price,
            Some(1500)
        );
        assert_eq!(db.active_students().await.unwrap()[0].price, Some(1500));

        // Ноль допустим, None стирает цену.
        assert!(db.set_student_price(ivan.id, Some(0)).await.unwrap());
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, Some(0));
        assert!(db.set_student_price(ivan.id, None).await.unwrap());
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, None);

        // Несуществующий ученик — false.
        assert!(!db.set_student_price(999, Some(100)).await.unwrap());

        // CHECK в базе: отрицательная цена не записывается.
        assert!(
            sqlx::query("UPDATE students SET price = ? WHERE id = ?")
                .bind(-1_i64)
                .bind(ivan.id)
                .execute(&db.pool)
                .await
                .is_err()
        );
        assert_eq!(db.student_by_id(ivan.id).await.unwrap().unwrap().price, None);

        // Возврат ученика в список сохраняет цену.
        db.set_student_price(ivan.id, Some(1500)).await.unwrap();
        assert!(db.deactivate_student(ivan.user_id).await.unwrap());
        let back = db.add_student(1, "Иван", None).await.unwrap();
        assert_eq!(back.id, ivan.id);
        assert_eq!(back.price, Some(1500));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_lesson_minutes_set_clear_and_check() {
        let path =
            std::env::temp_dir().join(format!("bot-test-lesson-minutes-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();

        // У нового ученика длительность не задана: и в RETURNING, и при чтении.
        assert_eq!(ivan.lesson_minutes, None);
        assert_eq!(
            db.student_by_id(ivan.id)
                .await
                .unwrap()
                .unwrap()
                .lesson_minutes,
            None
        );

        // Установка и чтение всеми способами.
        assert!(
            db.set_student_lesson_minutes(ivan.id, Some(90))
                .await
                .unwrap()
        );
        assert_eq!(
            db.student_by_id(ivan.id)
                .await
                .unwrap()
                .unwrap()
                .lesson_minutes,
            Some(90)
        );
        assert_eq!(
            db.student_by_user_id(1)
                .await
                .unwrap()
                .unwrap()
                .lesson_minutes,
            Some(90)
        );
        assert_eq!(
            db.active_students().await.unwrap()[0].lesson_minutes,
            Some(90)
        );

        // Пятое чтение: активные ученики родителя.
        db.upsert_user(&user(10, None, "Мама")).await.unwrap();
        sqlx::query("INSERT INTO parents (user_id, name, created_at) VALUES (10, 'Мама', ?)")
            .bind(Utc::now().trunc_subsecs(0))
            .execute(&db.pool)
            .await
            .unwrap();
        let mama: i64 = sqlx::query_scalar("SELECT id FROM parents WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        db.link_child(mama, ivan.id).await.unwrap();
        assert_eq!(
            db.children_of_parent(mama).await.unwrap()[0].lesson_minutes,
            Some(90)
        );

        // CHECK в базе: ноль и отрицательная длительность не записываются.
        assert!(
            db.set_student_lesson_minutes(ivan.id, Some(0))
                .await
                .is_err()
        );
        assert!(
            db.set_student_lesson_minutes(ivan.id, Some(-5))
                .await
                .is_err()
        );
        assert_eq!(
            db.student_by_id(ivan.id)
                .await
                .unwrap()
                .unwrap()
                .lesson_minutes,
            Some(90)
        );

        // None стирает длительность.
        assert!(db.set_student_lesson_minutes(ivan.id, None).await.unwrap());
        assert_eq!(
            db.student_by_id(ivan.id)
                .await
                .unwrap()
                .unwrap()
                .lesson_minutes,
            None
        );

        // Несуществующий ученик — false.
        assert!(!db.set_student_lesson_minutes(999, Some(60)).await.unwrap());

        // Возврат ученика в список сохраняет длительность.
        db.set_student_lesson_minutes(ivan.id, Some(90))
            .await
            .unwrap();
        assert!(db.deactivate_student(ivan.user_id).await.unwrap());
        let back = db.add_student(1, "Иван", None).await.unwrap();
        assert_eq!(back.id, ivan.id);
        assert_eq!(back.lesson_minutes, Some(90));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payments_crud_and_paid_transition() {
        use chrono::TimeZone;
        let (db, path) = test_db("payments-crud").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();

        // Создание без серии и с серией: поля как переданы, paid=0, paid_at пуст.
        let p1 = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        assert_eq!(p1.student_id, ivan.id);
        assert_eq!(p1.series_id, None);
        assert_eq!(p1.lessons, 4);
        assert_eq!(p1.amount, 6000);
        assert_eq!(p1.due, due);
        assert!(!p1.paid);
        assert_eq!(p1.paid_at, None);
        assert_eq!(p1.created_at, now);
        let p2 = db.add_payment(ivan.id, Some(777), None, 2, 3000, due, now).await.unwrap();
        assert_eq!(p2.series_id, Some(777));
        assert!(p2.id > p1.id);

        // Чтение: по id, списком новые сверху, чужой список пуст.
        assert_eq!(db.payment_by_id(p1.id).await.unwrap(), Some(p1.clone()));
        assert!(db.payment_by_id(999).await.unwrap().is_none());
        let ids: Vec<_> = db
            .payments_for_student(ivan.id)
            .await
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, [p2.id, p1.id]);
        assert!(db.payments_for_student(999).await.unwrap().is_empty());

        // CHECK и внешний ключ: lessons > 0, amount >= 0, ученик существует.
        assert!(db.add_payment(ivan.id, None, None, 0, 100, due, now).await.is_err());
        assert!(db.add_payment(ivan.id, None, None, 1, -1, due, now).await.is_err());
        assert!(db.add_payment(999, None, None, 1, 100, due, now).await.is_err());

        // Правка полей без paid: paid_at не трогается, created_at не меняется.
        let later = now + TimeDelta::hours(1);
        let new_due = NaiveDate::from_ymd_opt(2026, 11, 20).unwrap();
        let patch = PaymentPatch {
            paid: None,
            amount: Some(5000),
            due: Some(new_due),
            lessons: Some(5),
        };
        let edited = db.update_payment(p1.id, &patch, later).await.unwrap().unwrap();
        assert_eq!(edited.amount, 5000);
        assert_eq!(edited.due, new_due);
        assert_eq!(edited.lessons, 5);
        assert!(!edited.paid);
        assert_eq!(edited.paid_at, None);
        assert_eq!(edited.created_at, now);
        // Пустая правка ничего не меняет.
        assert_eq!(
            db.update_payment(p1.id, &PaymentPatch::default(), later).await.unwrap(),
            Some(edited.clone())
        );

        // Оплата ставит paid_at один раз; повторная оплата и правка суммы его не меняют.
        let paid = db
            .update_payment(
                p1.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                later,
            )
            .await
            .unwrap()
            .unwrap();
        assert!(paid.paid);
        assert_eq!(paid.paid_at, Some(later));
        let again = db
            .update_payment(
                p1.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                later + TimeDelta::hours(1),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.paid_at, Some(later));
        let edited_paid = db
            .update_payment(
                p1.id,
                &PaymentPatch { amount: Some(4500), ..Default::default() },
                later + TimeDelta::hours(2),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edited_paid.amount, 4500);
        assert_eq!(edited_paid.paid_at, Some(later));

        // Снятие оплаты очищает paid_at.
        let unpaid = db
            .update_payment(
                p1.id,
                &PaymentPatch { paid: Some(false), ..Default::default() },
                later + TimeDelta::hours(3),
            )
            .await
            .unwrap()
            .unwrap();
        assert!(!unpaid.paid);
        assert_eq!(unpaid.paid_at, None);

        // Несуществующий счёт и нарушение CHECK при правке: строка не меняется.
        assert!(db.update_payment(999, &PaymentPatch::default(), now).await.unwrap().is_none());
        assert!(
            db.update_payment(
                p1.id,
                &PaymentPatch { lessons: Some(0), ..Default::default() },
                now,
            )
            .await
            .is_err()
        );
        assert_eq!(db.payment_by_id(p1.id).await.unwrap().unwrap().lessons, 5);

        // Удаление.
        assert!(db.delete_payment(p1.id).await.unwrap());
        assert!(db.payment_by_id(p1.id).await.unwrap().is_none());
        assert_eq!(db.payments_for_student(ivan.id).await.unwrap().len(), 1);
        assert!(!db.delete_payment(p1.id).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payments_current_and_stats() {
        use chrono::TimeZone;
        let (db, path) = test_db("payments-stats").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let nov_from = Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();
        let dec_from = Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap();

        // Пустая база: нули и никакого текущего счёта.
        assert_eq!(
            db.payment_stats(nov_from, dec_from).await.unwrap(),
            PaymentStats { paid_count: 0, paid_amount: 0, unpaid_count: 0, unpaid_amount: 0 }
        );
        assert!(db.current_payment(ivan.id).await.unwrap().is_none());

        let p1 = db.add_payment(ivan.id, None, None, 1, 1000, due, nov_from).await.unwrap();
        let p2 = db.add_payment(ivan.id, None, None, 2, 2000, due, nov_from).await.unwrap();
        // Текущий — последний неоплаченный.
        assert_eq!(db.current_payment(ivan.id).await.unwrap().unwrap().id, p2.id);
        let paid_at = Utc.with_ymd_and_hms(2026, 11, 15, 10, 0, 0).unwrap();
        db.update_payment(p2.id, &PaymentPatch { paid: Some(true), ..Default::default() }, paid_at)
            .await
            .unwrap();
        assert_eq!(db.current_payment(ivan.id).await.unwrap().unwrap().id, p1.id);
        // Все оплачены: текущий — последний вообще.
        db.update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, paid_at)
            .await
            .unwrap();
        assert_eq!(db.current_payment(ivan.id).await.unwrap().unwrap().id, p2.id);

        // Месяц paid_at и неоплаченные без периода.
        assert_eq!(
            db.payment_stats(nov_from, dec_from).await.unwrap(),
            PaymentStats { paid_count: 2, paid_amount: 3000, unpaid_count: 0, unpaid_amount: 0 }
        );
        db.add_payment(ivan.id, None, None, 1, 500, due, nov_from).await.unwrap();
        let stats = db.payment_stats(nov_from, dec_from).await.unwrap();
        assert_eq!(stats.paid_count, 2);
        assert_eq!(stats.unpaid_count, 1);
        assert_eq!(stats.unpaid_amount, 500);

        // Границы месяца: полночь начала входит, полночь конца — нет.
        let m1 = db.add_payment(maria.id, None, None, 1, 700, due, nov_from).await.unwrap();
        db.update_payment(m1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, nov_from)
            .await
            .unwrap();
        let m2 = db.add_payment(maria.id, None, None, 1, 800, due, nov_from).await.unwrap();
        db.update_payment(m2.id, &PaymentPatch { paid: Some(true), ..Default::default() }, dec_from)
            .await
            .unwrap();
        let nov_stats = db.payment_stats(nov_from, dec_from).await.unwrap();
        assert_eq!(nov_stats.paid_count, 3);
        assert_eq!(nov_stats.paid_amount, 3700);
        let jan_from = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
        let dec_stats = db.payment_stats(dec_from, jan_from).await.unwrap();
        assert_eq!(dec_stats.paid_count, 1);
        assert_eq!(dec_stats.paid_amount, 800);

        // Мягкое удаление ученика: долг и оплаты остаются в статистике.
        db.deactivate_student(maria.user_id).await.unwrap();
        db.add_payment(maria.id, None, None, 1, 900, due, nov_from).await.unwrap();
        let stats = db.payment_stats(nov_from, dec_from).await.unwrap();
        assert_eq!(stats.paid_count, 3);
        assert_eq!(stats.unpaid_count, 2);
        assert_eq!(stats.unpaid_amount, 1400);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_series_options() {
        let (db, path) = test_db("payments-series").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let python = db.upsert_group("Python").await.unwrap();
        db.toggle_member(python.id, ivan.id).await.unwrap();
        let others = db.upsert_group("Другие").await.unwrap();
        db.toggle_member(others.id, maria.id).await.unwrap();

        // Серия Ивана: три урока, средний отменён — считаем только активные.
        let Booking::Added(own) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10), nov(17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.cancel_lesson(own[1].id).await.unwrap();
        // Разовый урок и полностью отменённая серия в список не попадают.
        db.add_lessons(Who::Student(ivan.id), &[nov(5)]).await.unwrap();
        let Booking::Added(dead) = db
            .add_lessons(Who::Student(ivan.id), &[nov(6), nov(13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.cancel_series(dead[0].id, nov(1).start).await.unwrap();
        // Серия группы Ивана и серия чужой группы.
        let Booking::Added(group) = db
            .add_lessons(Who::Group(python.id), &[nov(4), nov(11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(foreign) = db
            .add_lessons(Who::Group(others.id), &[nov(7), nov(14)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        // Только свои и групп-участника, по дате первого активного урока.
        let series = db.student_series(ivan.id).await.unwrap();
        assert_eq!(series.len(), 2);
        assert_eq!(series[0].series_id, own[0].id);
        assert_eq!(series[0].title, "Иван");
        assert_eq!(series[0].lessons, 2);
        assert_eq!(series[0].first, nov(3).start);
        assert_eq!(series[1].series_id, group[0].id);
        assert_eq!(series[1].title, "👥 Python");
        assert_eq!(series[1].lessons, 2);
        assert_eq!(series[1].first, nov(4).start);

        // Мария состоит только в «Других»: видит лишь их серию.
        let maria_series = db.student_series(maria.id).await.unwrap();
        assert_eq!(maria_series.len(), 1);
        assert_eq!(maria_series[0].series_id, foreign[0].id);
        assert_eq!(maria_series[0].title, "👥 Другие");
        assert_eq!(maria_series[0].lessons, 2);
        // Ученик без уроков: пустой список.
        let petr = pupil(&db, 3, "Пётр").await;
        assert!(db.student_series(petr.id).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_reminders_due_and_marks() {
        let (db, path) = test_db("payments-remind").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let web = pupil(&db, -1, "Веб").await;
        let today = NaiveDate::from_ymd_opt(2026, 11, 10).unwrap();
        let now = Utc::now().trunc_subsecs(0);

        let overdue = db
            .add_payment(
                ivan.id,
                None,
                None,
                1,
                1000,
                NaiveDate::from_ymd_opt(2026, 11, 5).unwrap(),
                now,
            )
            .await
            .unwrap();
        let soon = db
            .add_payment(
                ivan.id,
                None,
                None,
                2,
                2000,
                NaiveDate::from_ymd_opt(2026, 11, 12).unwrap(),
                now,
            )
            .await
            .unwrap();
        // Далёкий счёт (15.11) в окно 3 дня не попадает.
        db.add_payment(
            ivan.id,
            None,
            None,
            3,
            3000,
            NaiveDate::from_ymd_opt(2026, 11, 15).unwrap(),
            now,
        )
        .await
        .unwrap();

        // Окно включает просроченные; порядок по сроку; поля счёта и user_id на месте.
        let due = db.unpaid_payments_due(today, 3).await.unwrap();
        let ids: Vec<_> = due.iter().map(|r| r.id).collect();
        assert_eq!(ids, [overdue.id, soon.id]);
        assert_eq!(due[1].user_id, ivan.user_id);
        assert_eq!(due[1].lessons, 2);
        assert_eq!(due[1].amount, 2000);
        assert_eq!(due[1].due, soon.due);
        assert_eq!(due[1].sent_days, None);

        // Отметки: повтор не ломает, sent_days — самая близкая (MIN). Возврат:
        // true — отметка записана, false — уже была.
        assert!(db.mark_payment_reminded(soon.id, 3).await.unwrap());
        assert!(!db.mark_payment_reminded(soon.id, 3).await.unwrap());
        assert!(db.mark_payment_reminded(soon.id, 1).await.unwrap());
        let due = db.unpaid_payments_due(today, 3).await.unwrap();
        let soon_row = due.iter().find(|r| r.id == soon.id).unwrap();
        assert_eq!(soon_row.sent_days, Some(1));

        // Оплата убирает счёт из напоминаний.
        db.update_payment(soon.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now)
            .await
            .unwrap();
        let due = db.unpaid_payments_due(today, 3).await.unwrap();
        let ids: Vec<_> = due.iter().map(|r| r.id).collect();
        assert_eq!(ids, [overdue.id]);

        // Неактивный ученик выпадает; веб-ученик (user_id < 0) остаётся в выборке.
        let m = db.add_payment(maria.id, None, None, 1, 100, today, now).await.unwrap();
        let w = db.add_payment(web.id, None, None, 1, 100, today, now).await.unwrap();
        assert!(db.unpaid_payments_due(today, 3).await.unwrap().iter().any(|r| r.id == m.id));
        db.deactivate_student(maria.user_id).await.unwrap();
        let due = db.unpaid_payments_due(today, 3).await.unwrap();
        assert!(!due.iter().any(|r| r.id == m.id));
        assert!(due.iter().any(|r| r.id == w.id && r.user_id == -1));

        // Удаление счёта убирает и отметки, без ошибки внешнего ключа.
        assert!(db.mark_payment_reminded(overdue.id, 3).await.unwrap());
        assert!(db.delete_payment(overdue.id).await.unwrap());
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM payment_reminders_sent WHERE payment_id = ?",
        )
        .bind(overdue.id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_payment_modes_defaults_patch_and_reads() {
        use chrono::TimeZone;
        let (db, path) = test_db("pay-modes").await;
        let ivan = pupil(&db, 1, "Иван").await;

        // Значения по умолчанию: пакет и ученик — в RETURNING и во всех чтениях.
        assert_eq!(ivan.payment_mode_individual, PaymentMode::Package);
        assert_eq!(ivan.payment_mode_group, PaymentMode::Package);
        assert_eq!(ivan.payment_reminder_recipient, ReminderRecipient::Student);
        let by_id = db.student_by_id(ivan.id).await.unwrap().unwrap();
        assert_eq!(by_id.payment_mode_individual, PaymentMode::Package);
        assert_eq!(by_id.payment_mode_group, PaymentMode::Package);
        assert_eq!(by_id.payment_reminder_recipient, ReminderRecipient::Student);
        let by_user = db.student_by_user_id(1).await.unwrap().unwrap();
        assert_eq!(by_user.payment_mode_individual, PaymentMode::Package);
        assert_eq!(by_user.payment_mode_group, PaymentMode::Package);
        assert_eq!(by_user.payment_reminder_recipient, ReminderRecipient::Student);
        let active = db.active_students().await.unwrap();
        assert_eq!(active[0].payment_mode_individual, PaymentMode::Package);
        assert_eq!(active[0].payment_mode_group, PaymentMode::Package);
        assert_eq!(active[0].payment_reminder_recipient, ReminderRecipient::Student);

        // Полная правка меняет все три поля.
        let patch = StudentPaymentPatch {
            individual: Some(PaymentMode::PerLesson),
            group: Some(PaymentMode::PerLesson),
            recipient: Some(ReminderRecipient::Parent),
        };
        assert!(db.update_student_payment_settings(ivan.id, &patch).await.unwrap());
        let s = db.student_by_id(ivan.id).await.unwrap().unwrap();
        assert_eq!(s.payment_mode_individual, PaymentMode::PerLesson);
        assert_eq!(s.payment_mode_group, PaymentMode::PerLesson);
        assert_eq!(s.payment_reminder_recipient, ReminderRecipient::Parent);

        // Частичная правка: режимы остаются; пустая правка ничего не меняет.
        let partial = StudentPaymentPatch {
            recipient: Some(ReminderRecipient::Both),
            ..Default::default()
        };
        assert!(db.update_student_payment_settings(ivan.id, &partial).await.unwrap());
        let s = db.student_by_id(ivan.id).await.unwrap().unwrap();
        assert_eq!(s.payment_mode_individual, PaymentMode::PerLesson);
        assert_eq!(s.payment_mode_group, PaymentMode::PerLesson);
        assert_eq!(s.payment_reminder_recipient, ReminderRecipient::Both);
        assert!(
            db.update_student_payment_settings(ivan.id, &StudentPaymentPatch::default())
                .await
                .unwrap()
        );
        let s = db.student_by_id(ivan.id).await.unwrap().unwrap();
        assert_eq!(s.payment_mode_individual, PaymentMode::PerLesson);
        assert_eq!(s.payment_mode_group, PaymentMode::PerLesson);
        assert_eq!(s.payment_reminder_recipient, ReminderRecipient::Both);

        // Несуществующий ученик.
        assert!(!db.update_student_payment_settings(999, &patch).await.unwrap());

        // Пятый SELECT: ученики родителя несут те же настройки.
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 9, 0, 0).unwrap();
        db.upsert_user(&user(10, None, "Мама")).await.unwrap();
        db.create_invite("mama", "Мама", None, InviteKind::Parent, now, now + TimeDelta::days(7))
            .await
            .unwrap();
        let mama = db.accept_parent_invite("mama", 10, now).await.unwrap().unwrap().value;
        db.link_child(mama.id, ivan.id).await.unwrap();
        let children = db.children_of_parent(mama.id).await.unwrap();
        assert_eq!(children[0].payment_mode_individual, PaymentMode::PerLesson);
        assert_eq!(children[0].payment_mode_group, PaymentMode::PerLesson);
        assert_eq!(children[0].payment_reminder_recipient, ReminderRecipient::Both);

        // Реактивация сохраняет настройки.
        assert!(db.deactivate_student(1).await.unwrap());
        let back = db.add_student(1, "Иван", None).await.unwrap();
        assert_eq!(back.payment_mode_individual, PaymentMode::PerLesson);
        assert_eq!(back.payment_mode_group, PaymentMode::PerLesson);
        assert_eq!(back.payment_reminder_recipient, ReminderRecipient::Both);

        // CHECK: только допустимые значения.
        let bad_mode =
            sqlx::query("UPDATE students SET payment_mode_individual = 'weekly' WHERE id = ?")
                .bind(ivan.id)
                .execute(&db.pool)
                .await;
        assert!(bad_mode.is_err());
        let bad_recipient =
            sqlx::query("UPDATE students SET payment_reminder_recipient = 'tutor' WHERE id = ?")
                .bind(ivan.id)
                .execute(&db.pool)
                .await;
        assert!(bad_recipient.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_settings_lazy_upsert_phone_qr_and_check() {
        let (db, path) = test_db("pay-settings").await;

        // Свежая база: все поля None, чтение строку не создаёт.
        assert_eq!(db.payment_settings().await.unwrap(), PaymentSettings::default());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);

        // Телефон создаёт строку лениво; QR пока пуст.
        db.set_payment_phone(Some("+7 999 123-45-67")).await.unwrap();
        let s = db.payment_settings().await.unwrap();
        assert_eq!(s.phone, Some("+7 999 123-45-67".to_string()));
        assert_eq!(s.qr_path, None);
        assert_eq!(s.qr_filename, None);
        assert_eq!(s.qr_mime, None);
        assert_eq!(s.qr_size, None);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        // QR целиком; телефон сохраняется.
        db.set_payment_qr("rand1", "qr.png", "image/png", 2048).await.unwrap();
        let s = db.payment_settings().await.unwrap();
        assert_eq!(s.phone, Some("+7 999 123-45-67".to_string()));
        assert_eq!(s.qr_path, Some("rand1".to_string()));
        assert_eq!(s.qr_filename, Some("qr.png".to_string()));
        assert_eq!(s.qr_mime, Some("image/png".to_string()));
        assert_eq!(s.qr_size, Some(2048));

        // Замена QR: строка та же.
        db.set_payment_qr("rand2", "qr2.jpg", "image/jpeg", 4096).await.unwrap();
        let s = db.payment_settings().await.unwrap();
        assert_eq!(s.qr_path, Some("rand2".to_string()));
        assert_eq!(s.qr_filename, Some("qr2.jpg".to_string()));
        assert_eq!(s.qr_mime, Some("image/jpeg".to_string()));
        assert_eq!(s.qr_size, Some(4096));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        // CHECK: частичный QR запрещён.
        let partial =
            sqlx::query("UPDATE payment_settings SET qr_mime = NULL WHERE owner_id IS NULL")
                .execute(&db.pool)
                .await;
        assert!(partial.is_err());

        // Очистка QR не трогает телефон.
        db.clear_payment_qr().await.unwrap();
        let s = db.payment_settings().await.unwrap();
        assert_eq!(s.phone, Some("+7 999 123-45-67".to_string()));
        assert_eq!(s.qr_path, None);
        assert_eq!(s.qr_filename, None);
        assert_eq!(s.qr_mime, None);
        assert_eq!(s.qr_size, None);

        // Телефон стирается в None.
        db.set_payment_phone(None).await.unwrap();
        assert_eq!(db.payment_settings().await.unwrap().phone, None);

        // Вторая строка без владельца запрещена частичным индексом. SQLite
        // называет ключ-колонку как `таблица.колонка`, а частичный индекс по
        // выражению — как `index 'имя'`; это разные строки, проверяем точную.
        let second = sqlx::query("INSERT INTO payment_settings (id, phone) VALUES (2, 'x')")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            second.contains("UNIQUE constraint failed: index 'payment_settings_legacy_single'"),
            "{second}"
        );

        // Перезапуск: значения сохраняются.
        db.set_payment_phone(Some("+7 999 123-45-67")).await.unwrap();
        db.set_payment_qr("rand2", "qr2.jpg", "image/jpeg", 4096).await.unwrap();
        drop(db);
        let db = Db::connect(&format!("sqlite://{}", path.display())).await.unwrap();
        let s = db.payment_settings().await.unwrap();
        assert_eq!(s.phone, Some("+7 999 123-45-67".to_string()));
        assert_eq!(s.qr_path, Some("rand2".to_string()));
        assert_eq!(s.qr_filename, Some("qr2.jpg".to_string()));
        assert_eq!(s.qr_mime, Some("image/jpeg".to_string()));
        assert_eq!(s.qr_size, Some(4096));
        drop(db);
        let _ = std::fs::remove_file(&path);

        // Пустая база: очистка QR без строки — не ошибка и строку не создаёт.
        let (db, path) = test_db("pay-settings-empty").await;
        db.clear_payment_qr().await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_settings_are_per_tutor() {
        let (db, path) = test_db("pay-settings-owners").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_tutor(&db, 3, "Третий", "active").await;

        // У каждого кабинета свои телефон и QR; чужие значения не видны.
        db.scoped(1).set_payment_phone(Some("+1")).await.unwrap();
        db.scoped(2).set_payment_phone(Some("+2")).await.unwrap();
        db.scoped(1).set_payment_qr("q1", "a.png", "image/png", 10).await.unwrap();
        let first = db.scoped(1).payment_settings().await.unwrap();
        assert_eq!(first.phone.as_deref(), Some("+1"));
        assert_eq!(first.qr_path.as_deref(), Some("q1"));
        assert_eq!(first.qr_filename.as_deref(), Some("a.png"));
        assert_eq!(first.qr_mime.as_deref(), Some("image/png"));
        assert_eq!(first.qr_size, Some(10));
        let second = db.scoped(2).payment_settings().await.unwrap();
        assert_eq!(second.phone.as_deref(), Some("+2"));
        assert_eq!(second.qr_path, None);
        assert_eq!(second.qr_size, None);
        assert_eq!(db.scoped(3).payment_settings().await.unwrap(), PaymentSettings::default());

        // Очистка QR одного кабинета не трогает ни свой телефон, ни чужую строку.
        db.scoped(1).clear_payment_qr().await.unwrap();
        let first = db.scoped(1).payment_settings().await.unwrap();
        assert_eq!(first.phone.as_deref(), Some("+1"));
        assert_eq!(first.qr_path, None);
        assert_eq!(db.scoped(2).payment_settings().await.unwrap().phone.as_deref(), Some("+2"));

        // Ключ телефона — на кабинет, а не один счётчик строк.
        let dup = sqlx::query("INSERT INTO payment_settings (owner_id, phone) VALUES (1, 'x')")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            dup.contains("UNIQUE constraint failed: payment_settings.owner_id"),
            "{dup}"
        );
        sqlx::query("INSERT INTO payment_settings (owner_id, phone) VALUES (3, 'x')")
            .execute(&db.pool)
            .await
            .unwrap();

        // Безвладельная строка остаётся одна; кабинет её не видит и не меняет.
        sqlx::query("INSERT INTO payment_settings (owner_id, phone) VALUES (NULL, 'legacy')")
            .execute(&db.pool)
            .await
            .unwrap();
        let legacy = sqlx::query("INSERT INTO payment_settings (owner_id, phone) VALUES (NULL, 'legacy')")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            legacy.contains("UNIQUE constraint failed: index 'payment_settings_legacy_single'"),
            "{legacy}"
        );
        assert_eq!(db.scoped(1).payment_settings().await.unwrap().phone.as_deref(), Some("+1"));

        // Без кабинета на базе с несколькими кабинетами — отказ, не чужое чтение.
        let err = db.payment_settings().await.unwrap_err().to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn app_settings_seed_once_save_all_and_check() {
        let (db, path) = test_db("app-settings").await;

        // Пустая база: строки нет, чтение её не создаёт.
        assert_eq!(db.app_settings().await.unwrap(), None);
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);

        // Первый ensure засевает ровно одну строку значениями seed.
        let seed = AppSettings {
            digest_time: Some("21:00".to_string()),
            timezone: "Europe/Moscow".to_string(),
            work_start: "09:00".to_string(),
            work_end: "21:00".to_string(),
            step_minutes: 60,
            lesson_minutes: 60,
            reminder_minutes: "5,30,1440".to_string(),
            payment_reminder_days: "1,3".to_string(),
            homework_reminder_hours: "3,24".to_string(),
        };
        assert_eq!(db.ensure_app_settings(&seed).await.unwrap(), seed);
        assert_eq!(db.app_settings().await.unwrap().as_ref(), Some(&seed));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM app_settings")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(1, None)]);

        // Повторный ensure с другим seed не перезаписывает существующую строку.
        let other = AppSettings {
            digest_time: None,
            timezone: "UTC".to_string(),
            work_start: "10:00".to_string(),
            work_end: "18:00".to_string(),
            step_minutes: 30,
            lesson_minutes: 45,
            reminder_minutes: "10,60".to_string(),
            payment_reminder_days: "2,7".to_string(),
            homework_reminder_hours: "12".to_string(),
        };
        assert_eq!(db.ensure_app_settings(&other).await.unwrap(), seed);
        assert_eq!(db.app_settings().await.unwrap().as_ref(), Some(&seed));

        // save заменяет все девять колонок, включая digest_time = NULL.
        db.save_app_settings(&other).await.unwrap();
        assert_eq!(db.app_settings().await.unwrap().as_ref(), Some(&other));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM app_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 1);

        // Без кабинетов остаётся одна безвладельная строка: второй NULL-владелец
        // отвергается частичным индексом (остальные поля валидны, чтобы сработал
        // именно он, а не NOT NULL).
        let second = sqlx::query(
            "INSERT INTO app_settings (id, digest_time, timezone, work_start, work_end,
                 step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
                 homework_reminder_hours)
             VALUES (2, NULL, 'UTC', '09:00', '21:00', 60, 60, '5', '1', '3')",
        )
        .execute(&db.pool)
        .await
        .unwrap_err()
        .to_string();
        assert!(second.contains("index 'app_settings_legacy_single'"), "{second}");
        assert_eq!(db.app_settings().await.unwrap().as_ref(), Some(&other));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn app_settings_are_per_tutor() {
        let (db, path) = test_db("app-settings-owners").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;

        let first = AppSettings {
            digest_time: Some("21:00".to_string()),
            timezone: "Europe/Moscow".to_string(),
            work_start: "09:00".to_string(),
            work_end: "21:00".to_string(),
            step_minutes: 30,
            lesson_minutes: 60,
            reminder_minutes: "5,30".to_string(),
            payment_reminder_days: "1,3".to_string(),
            homework_reminder_hours: "3,24".to_string(),
        };
        let second = AppSettings {
            digest_time: None,
            timezone: "UTC".to_string(),
            work_start: "10:00".to_string(),
            work_end: "18:00".to_string(),
            step_minutes: 45,
            lesson_minutes: 45,
            reminder_minutes: "10,60".to_string(),
            payment_reminder_days: "2,7".to_string(),
            homework_reminder_hours: "12".to_string(),
        };

        // У каждого кабинета своя строка; повторный ensure её не перезаписывает.
        assert_eq!(db.scoped(1).ensure_app_settings(&first).await.unwrap(), first);
        assert_eq!(db.scoped(2).ensure_app_settings(&second).await.unwrap(), second);
        assert_eq!(db.scoped(1).ensure_app_settings(&second).await.unwrap(), first);
        assert_eq!(db.scoped(1).app_settings().await.unwrap().as_ref(), Some(&first));
        assert_eq!(db.scoped(2).app_settings().await.unwrap().as_ref(), Some(&second));

        // save первого кабинета не трогает второй.
        let mut saved = first.clone();
        saved.step_minutes = 90;
        db.scoped(1).save_app_settings(&saved).await.unwrap();
        assert_eq!(db.scoped(1).app_settings().await.unwrap().as_ref(), Some(&saved));
        assert_eq!(db.scoped(2).app_settings().await.unwrap().as_ref(), Some(&second));

        // Вторая строка того же владельца отвергается ключом owner_id.
        let dup = sqlx::query(
            "INSERT INTO app_settings (owner_id, timezone, work_start, work_end,
                 step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
                 homework_reminder_hours)
             VALUES (1, 'UTC', '09:00', '21:00', 60, 60, '5', '1', '3')",
        )
        .execute(&db.pool)
        .await
        .unwrap_err()
        .to_string();
        assert!(dup.contains("UNIQUE constraint failed: app_settings.owner_id"), "{dup}");

        // Безвладельный дескриптор при двух кабинетах отказывает: не угадывает.
        let err = db.app_settings().await.unwrap_err().to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");
        let err = db.save_app_settings(&first).await.unwrap_err().to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_warnings_idempotent_per_student_and_fk() {
        use chrono::TimeZone;
        let (db, path) = test_db("lesson-warnings").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lid = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 9, 0, 0).unwrap();

        // До предупреждения: ни отметки, ни строки.
        assert!(!db.lesson_warning_exists(lid, ivan.id).await.unwrap());
        assert!(db.lesson_warning(lid, ivan.id).await.unwrap().is_none());

        // Первое предупреждение создаёт строку с переданным временем.
        assert!(db.add_lesson_warning(lid, ivan.id, now).await.unwrap());
        assert!(db.lesson_warning_exists(lid, ivan.id).await.unwrap());
        assert_eq!(
            db.lesson_warning(lid, ivan.id).await.unwrap(),
            Some(LessonWarning { lesson_id: lid, student_id: ivan.id, warned_at: now })
        );

        // Повтор идемпотентен: исходное время сохраняется.
        assert!(!db.add_lesson_warning(lid, ivan.id, now + TimeDelta::hours(1)).await.unwrap());
        assert_eq!(db.lesson_warning(lid, ivan.id).await.unwrap().unwrap().warned_at, now);

        // Предупреждение на пару (урок, ученик), а не на урок целиком.
        assert!(db.add_lesson_warning(lid, maria.id, now).await.unwrap());

        // Отсутствующие урок и ученик отвергаются сторожем до вставки (не FK).
        assert!(db.add_lesson_warning(999, ivan.id, now).await.is_err());
        assert!(db.add_lesson_warning(lid, 999, now).await.is_err());

        // Статус урока база не проверяет: отменённый урок тоже принимает
        // предупреждение (проверки — на сервисе).
        let Booking::Added(more) = db
            .add_lessons(Who::Student(ivan.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lid2 = more[0].id;
        assert!(db.cancel_lesson(lid2).await.unwrap());
        assert!(db.add_lesson_warning(lid2, ivan.id, now).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn consumptions_insert_idempotent_and_guards() {
        use chrono::TimeZone;
        let (db, path) = test_db("consumptions-insert").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2) = (ls[0].id, ls[1].id);
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let p1 = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        db.update_payment(
            p1.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            now,
        )
        .await
        .unwrap();

        // Первая автоматическая строка создаётся с переданными полями.
        assert!(
            db.insert_consumption(p1.id, Some(l1), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        let row = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert_eq!(row.payment_id, p1.id);
        assert_eq!(row.lesson_id, Some(l1));
        assert_eq!(row.delta, -1);
        assert_eq!(row.reason, ConsumptionReason::Attended);
        assert_eq!(row.created_at, now);

        // UNIQUE (lesson_id, student_id) важнее причины и delta: повтор не меняет строку.
        assert!(
            !db.insert_consumption(
                p1.id,
                Some(l1),
                ivan.id,
                0,
                ConsumptionReason::Pending,
                now + TimeDelta::hours(1),
            )
            .await
            .unwrap()
        );
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap(), Some(row.clone()));

        // Другой урок и другой ученик — свои строки.
        assert!(
            db.insert_consumption(p1.id, Some(l2), ivan.id, 0, ConsumptionReason::Pending, now)
                .await
                .unwrap()
        );
        assert!(
            db.insert_consumption(p1.id, Some(l1), maria.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        // Одна строка на пару при любой причине: у (l2, ivan) уже pending.
        assert!(
            !db.insert_consumption(p1.id, Some(l2), ivan.id, -1, ConsumptionReason::Paid, now)
                .await
                .unwrap()
        );

        // Ручные правки: урок NULL, UNIQUE их не задевает.
        let m1 = db.add_manual_consumption(p1.id, ivan.id, -1, now).await.unwrap();
        let m2 = db.add_manual_consumption(p1.id, ivan.id, 1, now).await.unwrap();
        assert_ne!(m1.id, m2.id);
        for m in [&m1, &m2] {
            assert_eq!(m.lesson_id, None);
            assert_eq!(m.reason, ConsumptionReason::Manual);
        }

        // Чтение по id и по несуществующим парам.
        assert_eq!(db.consumption_by_id(m1.id).await.unwrap(), Some(m1.clone()));
        assert!(db.consumption_by_id(999).await.unwrap().is_none());
        assert!(db.consumption_for_lesson(999, ivan.id).await.unwrap().is_none());

        // CHECK: delta только -1/0/1, причина только из списка.
        let raw = "INSERT INTO payment_consumptions
                   (payment_id, lesson_id, student_id, delta, reason, created_at)
                   VALUES (?, ?, ?, ?, ?, ?)";
        assert!(
            sqlx::query(raw)
                .bind(p1.id)
                .bind(l2)
                .bind(maria.id)
                .bind(2)
                .bind("attended")
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );
        assert!(
            sqlx::query(raw)
                .bind(p1.id)
                .bind(l2)
                .bind(maria.id)
                .bind(-1)
                .bind("refund")
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );

        // Внешние ключи: OR IGNORE не глотает FK-ошибки.
        assert!(
            db.insert_consumption(999, Some(l2), maria.id, -1, ConsumptionReason::Attended, now)
                .await
                .is_err()
        );
        assert!(
            db.insert_consumption(p1.id, Some(999), maria.id, -1, ConsumptionReason::Attended, now)
                .await
                .is_err()
        );
        assert!(
            db.insert_consumption(p1.id, Some(l2), 999, -1, ConsumptionReason::Attended, now)
                .await
                .is_err()
        );

        // Plain INSERT без OR IGNORE: дубль пары — ошибка UNIQUE.
        assert!(
            sqlx::query(raw)
                .bind(p1.id)
                .bind(l1)
                .bind(ivan.id)
                .bind(-1)
                .bind("attended")
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn consumptions_balance_fifo_manual() {
        use chrono::TimeZone;
        let (db, path) = test_db("consumptions-fifo").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 10, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let Booking::Added(ls) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[at(10, 11), at(12, 13), at(14, 15), at(16, 17)],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2, l3, l4) = (ls[0].id, ls[1].id, ls[2].id, ls[3].id);
        let p1 = db.add_payment(ivan.id, None, None, 2, 3000, due, now).await.unwrap();
        // Два занятия: пара −1 ниже должна исчерпать счёт (остаток 0, FIFO уходит).
        let p2 = db.add_payment(ivan.id, None, None, 2, 4500, due, now).await.unwrap();
        let p3 = db.add_payment(ivan.id, None, None, 5, 7500, due, now).await.unwrap();

        // Неоплаченные счета не участвуют в FIFO, но остаток считается.
        assert!(db.fifo_payment(ivan.id).await.unwrap().is_none());
        assert_eq!(db.payment_balance(p1.id).await.unwrap(), Some(2));

        db.update_payment(
            p2.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            now + TimeDelta::hours(1),
        )
        .await
        .unwrap();
        db.update_payment(
            p1.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            now + TimeDelta::hours(2),
        )
        .await
        .unwrap();
        // Старейший paid_at важнее меньшего id.
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().map(|p| p.id), Some(p2.id));
        db.update_payment(
            p3.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            now + TimeDelta::hours(1),
        )
        .await
        .unwrap();
        // При равном paid_at решает меньший id.
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().map(|p| p.id), Some(p2.id));

        assert!(
            db.insert_consumption(p2.id, Some(l1), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        assert_eq!(db.payment_balance(p2.id).await.unwrap(), Some(1));
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().map(|p| p.id), Some(p2.id));
        assert!(
            db.insert_consumption(p2.id, Some(l2), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        assert_eq!(db.payment_balance(p2.id).await.unwrap(), Some(0));
        // p2 исчерпан; p3 оплачен раньше p1.
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().map(|p| p.id), Some(p3.id));

        // Ручные ±1 сосуществуют (урок NULL) и меняют остаток в обе стороны.
        let m1 = db.add_manual_consumption(p3.id, ivan.id, -1, now).await.unwrap();
        assert_eq!(m1.reason, ConsumptionReason::Manual);
        assert_eq!(m1.lesson_id, None);
        assert_eq!(m1.delta, -1);
        assert_eq!(db.payment_balance(p3.id).await.unwrap(), Some(4));
        let m2 = db.add_manual_consumption(p3.id, ivan.id, 1, now).await.unwrap();
        assert_ne!(m1.id, m2.id);
        assert_eq!(db.payment_balance(p3.id).await.unwrap(), Some(5));

        // Снятие оплаты убирает счёт из FIFO, но не меняет остаток.
        db.update_payment(
            p3.id,
            &PaymentPatch { paid: Some(false), ..Default::default() },
            now + TimeDelta::hours(3),
        )
        .await
        .unwrap();
        assert_eq!(db.fifo_payment(ivan.id).await.unwrap().map(|p| p.id), Some(p1.id));
        assert_eq!(db.payment_balance(p1.id).await.unwrap(), Some(2));
        assert_eq!(db.payment_balance(p3.id).await.unwrap(), Some(5));

        assert!(
            db.insert_consumption(p1.id, Some(l3), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        assert!(
            db.insert_consumption(p1.id, Some(l4), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        assert!(db.fifo_payment(ivan.id).await.unwrap().is_none());

        assert!(db.payment_balance(999).await.unwrap().is_none());
        assert!(db.fifo_payment(999).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn consumptions_resolve_and_lists() {
        use chrono::TimeZone;
        let (db, path) = test_db("consumptions-resolve").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        let Booking::Added(ind) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l3) = (ind[0].id, ind[1].id);
        let Booking::Added(gr) = db
            .add_lessons(Who::Group(g.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let l2 = gr[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 16, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let p1 = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        let p2 = db.add_payment(ivan.id, None, None, 2, 3000, due, now).await.unwrap();
        for p in [&p1, &p2] {
            db.update_payment(
                p.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                now,
            )
            .await
            .unwrap();
        }

        // Очередь: две pending-строки, новые сверху, с именем и уроком.
        assert!(
            db.insert_consumption(p1.id, Some(l1), ivan.id, 0, ConsumptionReason::Pending, now)
                .await
                .unwrap()
        );
        let r1 = db.consumption_for_lesson(l1, ivan.id).await.unwrap().unwrap();
        assert!(
            db.insert_consumption(
                p1.id,
                Some(l2),
                ivan.id,
                0,
                ConsumptionReason::Pending,
                now + TimeDelta::hours(1),
            )
            .await
            .unwrap()
        );
        let r2 = db.consumption_for_lesson(l2, ivan.id).await.unwrap().unwrap();
        let queue = db.pending_consumptions(ivan.id).await.unwrap();
        assert_eq!(queue.iter().map(|r| r.id).collect::<Vec<_>>(), [r2.id, r1.id]);
        assert_eq!(queue[0].student_name, "Иван");
        assert_eq!(queue[0].lesson_id, l2);
        assert_eq!(queue[0].lesson_title, "👥 Python");
        assert_eq!(queue[0].lesson_start, at(12, 13).start);
        assert_eq!(queue[0].created_at, now + TimeDelta::hours(1));
        assert_eq!(queue[1].lesson_title, "Иван");
        assert_eq!(queue[1].lesson_start, at(10, 11).start);

        // «Простить»: причина и delta меняются, счёт и время — нет; повтор не трогает.
        let forgiven = db.forgive_pending(r1.id).await.unwrap().unwrap();
        assert_eq!(forgiven.reason, ConsumptionReason::Forgiven);
        assert_eq!(forgiven.delta, 0);
        assert_eq!(forgiven.payment_id, p1.id);
        assert_eq!(forgiven.created_at, now);
        assert_eq!(
            db.pending_consumptions(ivan.id).await.unwrap().iter().map(|r| r.id).collect::<Vec<_>>(),
            [r2.id]
        );
        assert!(db.forgive_pending(r1.id).await.unwrap().is_none());
        assert!(db.burn_pending(r1.id, p2.id).await.unwrap().is_none());

        // «Списать»: FIFO на момент решения заменяет payment_id.
        let burned = db.burn_pending(r2.id, p2.id).await.unwrap().unwrap();
        assert_eq!(burned.reason, ConsumptionReason::AbsenceBurn);
        assert_eq!(burned.delta, -1);
        assert_eq!(burned.payment_id, p2.id);
        assert_eq!(burned.lesson_id, Some(l2));
        assert_eq!(burned.created_at, now + TimeDelta::hours(1));
        assert_eq!(db.payment_balance(p1.id).await.unwrap(), Some(4));
        assert_eq!(db.payment_balance(p2.id).await.unwrap(), Some(1));

        assert!(db.burn_pending(999, p1.id).await.unwrap().is_none());
        assert!(db.forgive_pending(999).await.unwrap().is_none());

        // Не-pending строки не решаются.
        assert!(
            db.insert_consumption(
                p1.id,
                Some(l3),
                ivan.id,
                -1,
                ConsumptionReason::Attended,
                now + TimeDelta::hours(2),
            )
            .await
            .unwrap()
        );
        let r3 = db.consumption_for_lesson(l3, ivan.id).await.unwrap().unwrap();
        assert!(db.burn_pending(r3.id, p1.id).await.unwrap().is_none());
        assert!(db.forgive_pending(r3.id).await.unwrap().is_none());
        let r4 = db.add_manual_consumption(p1.id, ivan.id, 1, now + TimeDelta::hours(3)).await.unwrap();

        // История: новые сверху, с началом урока; у ручной строки урока нет.
        let history = db.consumptions_for_student(ivan.id).await.unwrap();
        assert_eq!(
            history.iter().map(|r| r.id).collect::<Vec<_>>(),
            [r4.id, r3.id, r2.id, r1.id]
        );
        assert_eq!(
            history.iter().map(|r| r.lesson_start).collect::<Vec<_>>(),
            [None, Some(at(14, 15).start), Some(at(12, 13).start), Some(at(10, 11).start)]
        );
        assert_eq!(
            history.iter().map(|r| r.reason).collect::<Vec<_>>(),
            [
                ConsumptionReason::Manual,
                ConsumptionReason::Attended,
                ConsumptionReason::AbsenceBurn,
                ConsumptionReason::Forgiven,
            ]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn consumption_candidates_group_and_modes() {
        use chrono::TimeZone;
        let (db, path) = test_db("consumptions-scan-group").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let petr = pupil(&db, 3, "Пётр").await;
        let sasha = pupil(&db, 4, "Саша").await;
        let olga = pupil(&db, 5, "Ольга").await;
        db.update_student_payment_settings(
            maria.id,
            &StudentPaymentPatch { group: Some(PaymentMode::PerLesson), ..Default::default() },
        )
        .await
        .unwrap();
        db.update_student_payment_settings(
            olga.id,
            &StudentPaymentPatch { individual: Some(PaymentMode::PerLesson), ..Default::default() },
        )
        .await
        .unwrap();
        db.deactivate_student(3).await.unwrap();
        let g = db.upsert_group("Python").await.unwrap();
        for s in [&ivan, &maria, &petr, &sasha] {
            db.toggle_member(g.id, s.id).await.unwrap();
        }
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 18, 0, 0).unwrap();
        let Booking::Added(group_lessons) = db
            .add_lessons(Who::Group(g.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (gl1, gl2) = (group_lessons[0].id, group_lessons[1].id);
        let Booking::Added(ind) = db
            .add_lessons(Who::Student(ivan.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let il = ind[0].id;
        let Booking::Added(ol_lessons) = db
            .add_lessons(Who::Student(olga.id), &[at(16, 17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let ol = ol_lessons[0].id;
        db.set_attendance(gl1, Some(Attendance::Attended)).await.unwrap();
        db.set_attendance(gl2, Some(Attendance::Absent)).await.unwrap();
        db.set_attendance(il, Some(Attendance::Attended)).await.unwrap();
        db.set_attendance(ol, Some(Attendance::Attended)).await.unwrap();
        db.add_lesson_warning(gl2, ivan.id, now).await.unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let p1 = db.add_payment(ivan.id, None, None, 8, 12000, due, now).await.unwrap();
        db.update_payment(
            p1.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            now,
        )
        .await
        .unwrap();

        // Режим per_lesson, неактивный ученик и предупреждённый пропуск
        // фильтруются по-разному: warned=true остаётся в выборке, задача пропустит.
        let rows = db.consumption_candidates(now).await.unwrap();
        let pairs: Vec<_> = rows
            .iter()
            .map(|r| (r.lesson_id, r.student_id, r.attendance, r.warned))
            .collect();
        assert_eq!(
            pairs,
            [
                (gl1, ivan.id, Attendance::Attended, false),
                (gl1, sasha.id, Attendance::Attended, false),
                (gl2, ivan.id, Attendance::Absent, true),
                (gl2, sasha.id, Attendance::Absent, false),
                (il, ivan.id, Attendance::Attended, false),
            ]
        );
        for r in &rows[..4] {
            assert_eq!(r.lesson_title, "👥 Python");
        }
        assert_eq!(rows[0].student_name, "Иван");
        assert_eq!(rows[1].student_name, "Саша");
        assert_eq!(rows[0].starts_at, at(10, 11).start);
        assert_eq!(rows[2].starts_at, at(12, 13).start);
        assert_eq!(rows[4].lesson_title, "Иван");
        assert_eq!(rows[4].starts_at, at(14, 15).start);

        // Списанная пара исчезает из выборки, остальные не меняются.
        assert!(
            db.insert_consumption(p1.id, Some(gl1), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        let after = db.consumption_candidates(now).await.unwrap();
        let pairs: Vec<_> = after
            .iter()
            .map(|r| (r.lesson_id, r.student_id, r.attendance, r.warned))
            .collect();
        assert_eq!(
            pairs,
            [
                (gl1, sasha.id, Attendance::Attended, false),
                (gl2, ivan.id, Attendance::Absent, true),
                (gl2, sasha.id, Attendance::Absent, false),
                (il, ivan.id, Attendance::Attended, false),
            ]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn consumption_candidates_filters() {
        use chrono::TimeZone;
        let (db, path) = test_db("consumptions-scan-filters").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 16, 0, 0).unwrap();
        let Booking::Added(ls) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[at(10, 11), at(18, 19), at(15, 16), at(8, 9), at(6, 7)],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2, l3, _l4, l5) = (ls[0].id, ls[1].id, ls[2].id, ls[3].id, ls[4].id);
        db.set_attendance(l1, Some(Attendance::Attended)).await.unwrap();
        db.set_attendance(l2, Some(Attendance::Attended)).await.unwrap();
        db.set_attendance(l3, Some(Attendance::Attended)).await.unwrap();
        db.set_attendance(l5, Some(Attendance::Attended)).await.unwrap();
        db.cancel_lesson(l5).await.unwrap();
        let Booking::Added(mls) = db
            .add_lessons(Who::Student(maria.id), &[at(13, 14)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.set_attendance(mls[0].id, Some(Attendance::Attended)).await.unwrap();
        db.deactivate_student(2).await.unwrap();

        // Будущие, неотмеченные, отменённые уроки и неактивные ученики — мимо;
        // ends_at <= now включительно.
        let rows = db.consumption_candidates(now).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| (r.lesson_id, r.student_id)).collect::<Vec<_>>(),
            [(l1, ivan.id), (l3, ivan.id)]
        );

        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let p1 = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        db.update_payment(
            p1.id,
            &PaymentPatch { paid: Some(true), ..Default::default() },
            now,
        )
        .await
        .unwrap();
        // Pending-строка тоже убирает пару из выборки (NOT EXISTS любой строки).
        assert!(
            db.insert_consumption(p1.id, Some(l1), ivan.id, 0, ConsumptionReason::Pending, now)
                .await
                .unwrap()
        );
        let rows = db.consumption_candidates(now).await.unwrap();
        assert_eq!(
            rows.iter().map(|r| (r.lesson_id, r.student_id)).collect::<Vec<_>>(),
            [(l3, ivan.id)]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipts_add_list_count_and_guards() {
        use chrono::TimeZone;
        let (db, path) = test_db("receipts").await;
        let ivan = pupil(&db, 1, "Иван").await;
        db.upsert_user(&user(10, None, "Мама")).await.unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let p1 = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        let p2 = db.add_payment(ivan.id, None, None, 1, 1500, due, now).await.unwrap();

        // Пустые чтения: чеков нет, чужой id не находится.
        assert_eq!(db.receipt_count(p1.id).await.unwrap(), 0);
        assert!(db.receipts_for_payment(p1.id).await.unwrap().is_empty());
        assert_eq!(db.receipt_by_id(999).await.unwrap(), None);
        assert_eq!(db.receipt_count(999).await.unwrap(), 0);

        // Возвращается вся строка: поля как переданы, время без долей секунды.
        let r1 = db
            .add_receipt(p1.id, "rand1", "check1.png", "image/png", 2048, ReceiptRole::Student, ivan.user_id, now)
            .await
            .unwrap();
        assert_eq!(r1.payment_id, p1.id);
        assert_eq!(r1.path, "rand1");
        assert_eq!(r1.filename, "check1.png");
        assert_eq!(r1.mime, "image/png");
        assert_eq!(r1.size, 2048);
        assert_eq!(r1.uploader_role, ReceiptRole::Student);
        assert_eq!(r1.uploader_id, ivan.user_id);
        assert_eq!(r1.created_at, now);

        // Второй чек того же счёта разрешён; связь родителя проверяет сервис, не база.
        let r2 = db
            .add_receipt(p1.id, "rand2", "check2.pdf", "application/pdf", 4096, ReceiptRole::Parent, 10, now + TimeDelta::hours(1))
            .await
            .unwrap();
        let r3 = db
            .add_receipt(p2.id, "rand3", "check3.jpg", "image/jpeg", 1024, ReceiptRole::Student, ivan.user_id, now)
            .await
            .unwrap();

        // Список новые сверху; счётчики и чтение по id.
        let ids: Vec<_> = db.receipts_for_payment(p1.id).await.unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids, [r2.id, r1.id]);
        let ids: Vec<_> = db.receipts_for_payment(p2.id).await.unwrap().iter().map(|r| r.id).collect();
        assert_eq!(ids, [r3.id]);
        assert_eq!(db.receipt_count(p1.id).await.unwrap(), 2);
        assert_eq!(db.receipt_count(p2.id).await.unwrap(), 1);
        assert_eq!(db.receipt_by_id(r1.id).await.unwrap(), Some(r1.clone()));

        // Загрузка чека не отмечает счёт оплаченным.
        assert!(!db.payment_by_id(p1.id).await.unwrap().unwrap().paid);

        // CHECK: роль только student/parent; NOT NULL: path обязателен.
        let raw = "INSERT INTO payment_receipts
                   (payment_id, path, filename, mime, size, uploader_role, uploader_id, created_at)
                   VALUES (?, ?, ?, ?, ?, ?, ?, ?)";
        assert!(
            sqlx::query(raw)
                .bind(p1.id)
                .bind("rand4")
                .bind("check4.png")
                .bind("image/png")
                .bind(1)
                .bind("tutor")
                .bind(ivan.user_id)
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );
        assert!(
            sqlx::query(raw)
                .bind(p1.id)
                .bind(Option::<String>::None)
                .bind("check4.png")
                .bind("image/png")
                .bind(1)
                .bind("student")
                .bind(ivan.user_id)
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );

        // Внешние ключи: счёт и загрузивший существуют.
        assert!(
            db.add_receipt(999, "rand5", "check5.png", "image/png", 1, ReceiptRole::Student, ivan.user_id, now)
                .await
                .is_err()
        );
        assert!(
            db.add_receipt(p1.id, "rand5", "check5.png", "image/png", 1, ReceiptRole::Student, 999, now)
                .await
                .is_err()
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_lesson_id_round_trip() {
        use chrono::TimeZone;
        let (db, path) = test_db("payment-lesson-id").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let l1 = ls[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();

        // Создание: пакетный счёт без урока, per_lesson — с уроком и одним занятием.
        let pack = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        assert_eq!(pack.lesson_id, None);
        let per = db.add_payment(ivan.id, None, Some(l1), 1, 1500, due, now).await.unwrap();
        assert_eq!(per.lesson_id, Some(l1));
        assert_eq!(per.lessons, 1);

        // Все чтения несут lesson_id: по id, списком, текущий счёт.
        assert_eq!(db.payment_by_id(per.id).await.unwrap().unwrap().lesson_id, Some(l1));
        let list = db.payments_for_student(ivan.id).await.unwrap();
        assert_eq!(list.iter().map(|p| p.id).collect::<Vec<_>>(), [per.id, pack.id]);
        assert_eq!(list[0].lesson_id, Some(l1));
        assert_eq!(list[1].lesson_id, None);
        let current = db.current_payment(ivan.id).await.unwrap().unwrap();
        assert_eq!(current.id, per.id);
        assert_eq!(current.lesson_id, Some(l1));

        // Правка не трогает lesson_id (SET без него), но RETURNING его несёт.
        let edited = db
            .update_payment(per.id, &PaymentPatch { amount: Some(1600), ..Default::default() }, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(edited.amount, 1600);
        assert_eq!(edited.lesson_id, Some(l1));

        // Напоминания: p.* подхватывает новую колонку (PaymentReminder).
        let rows = db.unpaid_payments_due(due, 3).await.unwrap();
        let per_row = rows.iter().find(|r| r.id == per.id).unwrap();
        assert_eq!(per_row.lesson_id, Some(l1));
        let pack_row = rows.iter().find(|r| r.id == pack.id).unwrap();
        assert_eq!(pack_row.lesson_id, None);

        // FIFO несёт lesson_id; остаток = lessons + SUM(delta) не меняется.
        db.update_payment(per.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now)
            .await
            .unwrap();
        let fifo = db.fifo_payment(ivan.id).await.unwrap().unwrap();
        assert_eq!(fifo.id, per.id);
        assert_eq!(fifo.lesson_id, Some(l1));
        db.update_payment(pack.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now)
            .await
            .unwrap();
        assert!(
            db.insert_consumption(per.id, Some(l1), ivan.id, -1, ConsumptionReason::Paid, now)
                .await
                .unwrap()
        );
        assert_eq!(db.payment_balance(per.id).await.unwrap(), Some(0));
        let fifo = db.fifo_payment(ivan.id).await.unwrap().unwrap();
        assert_eq!(fifo.id, pack.id);
        assert_eq!(fifo.lesson_id, None);

        // Внешний ключ урока и прежний CHECK занятий с новым порядком аргументов.
        assert!(db.add_payment(ivan.id, None, Some(999), 1, 100, due, now).await.is_err());
        assert!(db.add_payment(ivan.id, None, None, 0, 100, due, now).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_for_lesson_lookup() {
        use chrono::TimeZone;
        let (db, path) = test_db("payment-for-lesson").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let Booking::Added(il) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2) = (il[0].id, il[1].id);
        let Booking::Added(ml) = db
            .add_lessons(Who::Student(maria.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        let Booking::Added(gl) = db
            .add_lessons(Who::Group(g.id), &[at(16, 17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 18, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();

        // Счетов ещё нет.
        assert_eq!(db.payment_for_lesson(ivan.id, l1).await.unwrap(), None);

        // Неоплаченный счёт тоже находится: бейдж unpaid берётся из него.
        let a = db.add_payment(ivan.id, None, Some(l1), 1, 1500, due, now).await.unwrap();
        assert_eq!(db.payment_for_lesson(ivan.id, l1).await.unwrap(), Some(a.clone()));

        // Последний созданный важнее; оплата не меняет поиск.
        let b = db.add_payment(ivan.id, None, Some(l1), 1, 1600, due, now).await.unwrap();
        assert_eq!(db.payment_for_lesson(ivan.id, l1).await.unwrap(), Some(b.clone()));
        db.update_payment(b.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now)
            .await
            .unwrap();
        let found = db.payment_for_lesson(ivan.id, l1).await.unwrap().unwrap();
        assert_eq!(found.id, b.id);
        assert!(found.paid);

        // Изоляция по уроку и ученику; пакетные счета не находятся.
        assert_eq!(db.payment_for_lesson(ivan.id, l2).await.unwrap(), None);
        assert_eq!(db.payment_for_lesson(maria.id, l1).await.unwrap(), None);
        db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        assert_eq!(db.payment_for_lesson(ivan.id, l2).await.unwrap(), None);

        // Групповой урок не отличается: у каждого участника свой счёт.
        let gp = db.add_payment(ivan.id, None, Some(gl[0].id), 1, 1500, due, now).await.unwrap();
        assert_eq!(db.payment_for_lesson(ivan.id, gl[0].id).await.unwrap(), Some(gp.clone()));
        let mp = db.add_payment(maria.id, None, Some(ml[0].id), 1, 1500, due, now).await.unwrap();
        assert_eq!(db.payment_for_lesson(maria.id, ml[0].id).await.unwrap(), Some(mp.clone()));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn delete_payment_cleans_receipts_and_ledger() {
        use chrono::TimeZone;
        let (db, path) = test_db("payment-delete-children").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(ls) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let l1 = ls[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        let p1 = db.add_payment(ivan.id, None, None, 4, 6000, due, now).await.unwrap();
        db.update_payment(p1.id, &PaymentPatch { paid: Some(true), ..Default::default() }, now)
            .await
            .unwrap();
        let r1 = db
            .add_receipt(p1.id, "rand1", "check.png", "image/png", 2048, ReceiptRole::Student, ivan.user_id, now)
            .await
            .unwrap();
        assert!(
            db.insert_consumption(p1.id, Some(l1), ivan.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        db.mark_payment_reminded(p1.id, 3).await.unwrap();

        // Удаление убирает все дочерние строки: напоминания, чеки, журнал.
        assert!(db.delete_payment(p1.id).await.unwrap());
        assert_eq!(db.receipt_count(p1.id).await.unwrap(), 0);
        assert_eq!(db.receipt_by_id(r1.id).await.unwrap(), None);
        assert_eq!(db.consumption_for_lesson(l1, ivan.id).await.unwrap(), None);
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_receipts")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(receipts, 0);
        let consumptions: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_consumptions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(consumptions, 0);
        let marks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_reminders_sent")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(marks, 0);

        // Повторное удаление — не ошибка. Файлы на диске база не трогает.
        assert!(!db.delete_payment(p1.id).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sessions_expire_and_delete() {
        let path =
            std::env::temp_dir().join(format!("bot-test-sessions-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        db.create_session(1, "hash1", now, expires).await.unwrap();

        // Живая сессия: и сейчас, и за секунду до истечения.
        assert_eq!(db.session_user("hash1", now).await.unwrap(), Some(1));
        assert_eq!(
            db.session_user("hash1", expires - TimeDelta::seconds(1))
                .await
                .unwrap(),
            Some(1)
        );
        // Граница строгая: в момент expires_at сессия уже недействительна.
        assert_eq!(db.session_user("hash1", expires).await.unwrap(), None);
        assert_eq!(db.session_user("unknown", now).await.unwrap(), None);

        // Внешний ключ: сессию нельзя создать для несуществующего пользователя.
        assert!(db.create_session(999, "hash2", now, expires).await.is_err());

        // Удаление: сессия исчезает, повторное удаление — не ошибка.
        db.delete_session("hash1").await.unwrap();
        assert_eq!(db.session_user("hash1", now).await.unwrap(), None);
        db.delete_session("hash1").await.unwrap();

        // Строка пользователя пропала (защитная ветка `session_viewer`): сессия
        // ещё числится в базе, но пользователя по её id уже нет.
        db.create_session(1, "hash3", now, expires).await.unwrap();
        let mut conn = db.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = 1")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        assert_eq!(db.session_user("hash3", now).await.unwrap(), Some(1));
        assert!(db.user_by_id(1).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn session_viewer_reports_stored_and_resolved_tutor() {
        let (db, path) = test_db("session-viewer-tutor").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        db.add_student(42, "Маша", None).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);

        // Дескриптор кабинета пишет кабинет; сессия его и показывает.
        db.scoped(1)
            .create_session(42, "bound", now, expires)
            .await
            .unwrap();
        let viewer = db.session_viewer("bound", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, Some(1));
        assert_eq!(viewer.tutor, Some(1));

        // Общий дескриптор пишет прежнюю форму; кабинет выводится правилом 5.
        db.create_session(42, "legacy", now, expires).await.unwrap();
        let viewer = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, Some(1));

        // Посторонний: сессия жива, кабинета нет.
        db.upsert_user(&user(777, None, "Гость")).await.unwrap();
        db.create_session(777, "stranger", now, expires).await.unwrap();
        let viewer = db.session_viewer("stranger", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, None);

        // Сохранённый кабинет, в котором пользователь не состоит: не обслуживается.
        db.upsert_user(&user(888, None, "Чужой")).await.unwrap();
        db.scoped(1)
            .create_session(888, "foreign", now, expires)
            .await
            .unwrap();
        let viewer = db.session_viewer("foreign", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, Some(1));
        assert_eq!(viewer.tutor, None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Прежняя сессия без кабинета не угадывает владельца у общей личности:
    /// Telegram-only аккаунт, чьи членства оказались в двух кабинетах (в том
    /// числе после миграции), остаётся без кабинета. Связанные проверенные
    /// сессии каждого кабинета и единственный прежний кабинет работают как раньше.
    #[tokio::test]
    async fn unbound_shared_session_does_not_drift_to_a_workspace() {
        let (db, path) = test_db("session-unbound-shared").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(42, None, "Общая")).await.unwrap();
        db.scoped(1).add_student(42, "Общая", None).await.unwrap();

        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        // Пока членство одно, прежняя строка резолвится правилом 5.
        db.create_session(42, "legacy", now, expires).await.unwrap();
        db.scoped(1).create_session(42, "bound-a", now, expires).await.unwrap();
        let legacy = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(legacy.stored_tutor, None);
        assert_eq!(legacy.tutor, Some(1));
        let bound = db.session_viewer("bound-a", now).await.unwrap().unwrap();
        assert_eq!(bound.stored_tutor, Some(1));
        assert_eq!(bound.tutor, Some(1));

        // Членство появилось после миграции: прежняя строка не переезжает ни в
        // один кабинет и не получает роль.
        db.scoped(2).add_student(42, "Общая", None).await.unwrap();
        db.scoped(2).create_session(42, "bound-b", now, expires).await.unwrap();
        let legacy = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(legacy.stored_tutor, None);
        assert_eq!(legacy.tutor, None);
        assert!(legacy.student.is_none());
        assert!(legacy.parent.is_none());

        // Связанные с кабинетом проверенные сессии остаются в своих кабинетах.
        for (token, tutor) in [("bound-a", 1), ("bound-b", 2)] {
            let viewer = db.session_viewer(token, now).await.unwrap().unwrap();
            assert_eq!(viewer.stored_tutor, Some(tutor));
            assert_eq!(viewer.tutor, Some(tutor));
            assert_eq!(viewer.student.as_ref().map(|row| row.user_id), Some(42));
        }

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Прежняя сессия без кабинета следует только единственному владельцу
    /// членств: сохранённый `active_tutor_id` старой неоднозначной пары без
    /// членства не доказывает выбор. Свой кабинет репетитора и единственное
    /// членство резолвятся как раньше.
    #[tokio::test]
    async fn unbound_session_requires_sole_membership_owner() {
        let (db, path) = test_db("session-unbound-owner").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        sqlx::query(
            "UPDATE users SET role = NULL, legacy_ambiguous = 1, active_tutor_id = 2
             WHERE id = 10",
        )
        .execute(&db.pool)
        .await
        .unwrap();

        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        db.create_session(10, "legacy", now, expires).await.unwrap();
        // Сохранён кабинет 2, а членство одно — в кабинете 1: сессия не выбирает.
        let viewer = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, None);
        assert!(viewer.student.is_none());
        assert!(viewer.parent.is_none());

        // То же единственное членство без сохранённого выбора резолвится.
        sqlx::query("UPDATE users SET legacy_ambiguous = 0, active_tutor_id = NULL WHERE id = 10")
            .execute(&db.pool)
            .await
            .unwrap();
        let viewer = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, Some(1));
        assert_eq!(viewer.student.unwrap().user_id, 10);

        // Свой кабинет репетитора сохраняется и при членстве в другом.
        seed_tutor(&db, 20, "Свой", "active").await;
        db.scoped(1).add_student(20, "Свой", None).await.unwrap();
        db.create_session(20, "own", now, expires).await.unwrap();
        let viewer = db.session_viewer("own", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, Some(20));

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Строка без владельца резолвится только единственным активным кабинетом
    /// (переходное правило старых данных); второй кабинет делает её неразличимой.
    #[tokio::test]
    async fn unbound_session_keeps_null_owner_fallback() {
        let (db, path) = test_db("session-unbound-null").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_student_row(&db, 30, None, true).await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        db.create_session(30, "legacy", now, expires).await.unwrap();

        let viewer = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(viewer.stored_tutor, None);
        assert_eq!(viewer.tutor, Some(1));
        assert_eq!(viewer.student.unwrap().user_id, 30);

        seed_tutor(&db, 2, "Второй", "active").await;
        let viewer = db.session_viewer("legacy", now).await.unwrap().unwrap();
        assert_eq!(viewer.tutor, None);
        assert!(viewer.student.is_none());

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Второй активный кабинет и пользователь с разными ролями в двух
    /// кабинетах: ученик в 2 и родитель в 1. Приложение такую пару создать не
    /// даёт (проверки ролей), поэтому строки пишутся напрямую — данные старых баз.
    async fn mixed_role_rows(db: &Db, user_id: i64) {
        let now = Utc::now().trunc_subsecs(0);
        db.upsert_user(&user(2, None, "Борис")).await.unwrap();
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Борис', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        db.upsert_user(&user(user_id, None, "Оба")).await.unwrap();
        sqlx::query(
            "INSERT INTO parents (user_id, name, created_at, owner_id)
             VALUES (?, 'Оба', ?, 1)",
        )
        .bind(user_id)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO students (user_id, name, owner_id) VALUES (?, 'Оба', 2)")
            .bind(user_id)
            .execute(&db.pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn session_viewer_scopes_role_records_to_served_tutor() {
        let (db, path) = test_db("session-viewer-role-scope").await;
        db.bootstrap_owner(1).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);

        // Пока кабинет единственный, строка без владельца видна; у
        // приостановленного единственного — уже нет.
        db.upsert_user(&user(43, None, "Без владельца")).await.unwrap();
        sqlx::query("INSERT INTO students (user_id, name) VALUES (43, 'Без владельца')")
            .execute(&db.pool)
            .await
            .unwrap();
        let (student, parent) = db.scoped(1).role_records(43).await.unwrap();
        assert!(student.is_some());
        assert!(parent.is_none());
        sqlx::query("UPDATE tutors SET status = 'suspended' WHERE id = 1")
            .execute(&db.pool)
            .await
            .unwrap();
        let (student, _) = db.scoped(1).role_records(43).await.unwrap();
        assert!(student.is_none());
        sqlx::query("UPDATE tutors SET status = 'active' WHERE id = 1")
            .execute(&db.pool)
            .await
            .unwrap();

        mixed_role_rows(&db, 42).await;

        // Строка без владельца больше не угадывается: в базе два кабинета.
        let (student, parent) = db.scoped(1).role_records(43).await.unwrap();
        assert!(student.is_none());
        assert!(parent.is_none());

        db.scoped(1).create_session(42, "a", now, expires).await.unwrap();
        db.scoped(2).create_session(42, "b", now, expires).await.unwrap();

        // Родитель в 1 не становится учеником из 2.
        let a = db.session_viewer("a", now).await.unwrap().unwrap();
        assert_eq!(a.tutor, Some(1));
        assert!(a.student.is_none());
        assert_eq!(a.parent.unwrap().user_id, 42);

        // И наоборот: ученик в 2 не становится родителем из 1.
        let b = db.session_viewer("b", now).await.unwrap().unwrap();
        assert_eq!(b.tutor, Some(2));
        assert_eq!(b.student.unwrap().user_id, 42);
        assert!(b.parent.is_none());

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn create_session_stores_tutor_from_handle() {
        let (db, path) = test_db("session-tutor").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);

        // Общий дескриптор пишет прежнюю форму строки: кабинета нет.
        db.create_session(42, "plain", now, expires).await.unwrap();
        let tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM sessions WHERE token_hash = 'plain'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(tutor, None);

        // Дескриптор кабинета записывает свой кабинет.
        db.scoped(1)
            .create_session(42, "scoped", now, expires)
            .await
            .unwrap();
        let tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM sessions WHERE token_hash = 'scoped'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(tutor, Some(1));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn devices_upsert_move_and_delete() {
        let path =
            std::env::temp_dir().join(format!("bot-test-devices-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        // Внешний ключ включён: строки пользователей обязательны.
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Пётр")).await.unwrap();
        let t1 = Utc::now().trunc_subsecs(0);
        let t2 = t1 + TimeDelta::seconds(10);

        db.upsert_device("tok", 1, t1).await.unwrap();
        assert_eq!(db.devices_of_user(1).await.unwrap(), ["tok"]);
        assert!(db.devices_of_user(2).await.unwrap().is_empty());

        // Токен переезжает: владелец меняется, created_at остаётся от первой регистрации.
        db.upsert_device("tok", 2, t2).await.unwrap();
        assert!(db.devices_of_user(1).await.unwrap().is_empty());
        assert_eq!(db.devices_of_user(2).await.unwrap(), ["tok"]);
        let (owner, created, updated) = sqlx::query_as::<_, (i64, DateTime<Utc>, DateTime<Utc>)>(
            "SELECT user_id, created_at, updated_at FROM devices WHERE token = ?",
        )
        .bind("tok")
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!((owner, created, updated), (2, t1, t2));

        // Внешний ключ: устройства несуществующего пользователя не бывает.
        assert!(db.upsert_device("x", 999, t1).await.is_err());

        // Удаление только владельцем; чужой или отсутствующий токен — не ошибка.
        db.delete_device("tok", 1).await.unwrap();
        assert_eq!(db.devices_of_user(2).await.unwrap(), ["tok"]);
        db.delete_device("tok", 2).await.unwrap();
        assert!(db.devices_of_user(2).await.unwrap().is_empty());
        db.delete_device("tok", 1).await.unwrap();
        db.delete_device("tok", 2).await.unwrap();

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_logins_one_time_and_expiry() {
        let path =
            std::env::temp_dir().join(format!("bot-test-web-logins-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        let now = Utc::now().trunc_subsecs(0);
        let expires = web_login::expires_at(now);
        db.create_web_login("tok1", 42, now, expires).await.unwrap();

        // Неизвестный токен — отказ, строка не создаётся.
        assert_eq!(
            db.take_web_login("unknown", now).await.unwrap(),
            Err(WebLoginError::NotFound)
        );

        // Обмен за секунду до истечения проходит; повтор — уже «использована».
        assert_eq!(
            db.take_web_login("tok1", expires - TimeDelta::seconds(1))
                .await
                .unwrap(),
            Ok(42)
        );
        assert_eq!(
            db.take_web_login("tok1", now).await.unwrap(),
            Err(WebLoginError::Used)
        );
        // Использованная — «использована», даже если заодно и просрочена.
        assert_eq!(
            db.take_web_login("tok1", expires + TimeDelta::hours(1))
                .await
                .unwrap(),
            Err(WebLoginError::Used)
        );
        // Строка легла с нужным токеном и пользователем и читается в модель.
        let row = sqlx::query_as::<_, WebLogin>(
            "SELECT token, user_id, created_at, expires_at, used_at
             FROM web_logins WHERE token = 'tok1'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(row.token, "tok1");
        assert_eq!(row.user_id, 42);
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM web_logins WHERE token = 'tok1'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_some());

        // Просроченная и не использованная: граница строгая (expires_at == now),
        // отказ не тратит ссылку — used_at остаётся NULL.
        db.create_web_login("tok2", 42, now - TimeDelta::minutes(10), now)
            .await
            .unwrap();
        assert_eq!(
            db.take_web_login("tok2", now).await.unwrap(),
            Err(WebLoginError::Expired)
        );
        assert_eq!(
            db.take_web_login("tok2", now).await.unwrap(),
            Err(WebLoginError::Expired)
        );
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM web_logins WHERE token = 'tok2'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_none());

        // Токен — первичный ключ: дубликат не вставляется.
        assert!(db.create_web_login("tok1", 43, now, expires).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_login_records_tutor() {
        let (db, path) = test_db("web-login-tutor").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = web_login::expires_at(now);

        // Общий дескриптор пишет прежнюю форму строки: кабинета нет.
        db.create_web_login("plain", 42, now, expires).await.unwrap();
        let tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_logins WHERE token = 'plain'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(tutor, None);

        // Дескриптор кабинета записывает свой кабинет.
        db.scoped(1)
            .create_web_login("scoped", 42, now, expires)
            .await
            .unwrap();
        let tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_logins WHERE token = 'scoped'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(tutor, Some(1));
        // Обмен ссылки не изменился.
        assert_eq!(db.take_web_login("scoped", now).await.unwrap(), Ok(42));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_login_tutor_reads_bound_and_legacy_rows() {
        let (db, path) = test_db("web-login-read-tutor").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = web_login::expires_at(now);

        // Прежняя ссылка без кабинета: строка есть, кабинет NULL.
        db.create_web_login("plain", 42, now, expires).await.unwrap();
        assert_eq!(db.web_login_tutor("plain").await.unwrap(), Some(None));

        // Ссылка кабинета: кабинет читается как есть.
        db.scoped(1)
            .create_web_login("scoped", 42, now, expires)
            .await
            .unwrap();
        assert_eq!(db.web_login_tutor("scoped").await.unwrap(), Some(Some(1)));

        // Неизвестный токен — строки нет.
        assert_eq!(db.web_login_tutor("unknown").await.unwrap(), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn telegram_link_one_time_and_expiry() {
        let (db, path) = open_web("telegram-link-expiry").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = web_login::expires_at(now);
        let stranger = user(42, Some("tg"), "Гость");

        // Неизвестный токен — отказ.
        assert_eq!(
            db.accept_telegram_link("unknown", &stranger, now)
                .await
                .unwrap(),
            Err(TelegramLinkError::NotFound)
        );

        // За секунду до истечения проходит; повтор — «использована».
        // Строка web-аккаунта должна существовать: привязка опирается на неё.
        db.upsert_user(&user(777, None, "Гость")).await.unwrap();
        db.create_telegram_link("tok1", 777, now, expires)
            .await
            .unwrap();
        assert_eq!(
            db.accept_telegram_link("tok1", &stranger, expires - TimeDelta::seconds(1))
                .await
                .unwrap(),
            Ok(())
        );
        assert_eq!(
            db.accept_telegram_link("tok1", &stranger, now)
                .await
                .unwrap(),
            Err(TelegramLinkError::Used)
        );
        // Использованная — «использована», даже если заодно и просрочена.
        assert_eq!(
            db.accept_telegram_link("tok1", &stranger, expires + TimeDelta::hours(1))
                .await
                .unwrap(),
            Err(TelegramLinkError::Used)
        );

        // Просроченная и не использованная: отказ не тратит ссылку.
        db.create_telegram_link("tok2", 778, now - TimeDelta::minutes(10), now)
            .await
            .unwrap();
        assert_eq!(
            db.accept_telegram_link("tok2", &stranger, now)
                .await
                .unwrap(),
            Err(TelegramLinkError::Expired)
        );
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM telegram_links WHERE token = 'tok2'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_none());

        // Токен — первичный ключ: дубликат не вставляется.
        assert!(db.create_telegram_link("tok1", 779, now, expires).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn merge_moves_rows_and_keeps_password() {
        let (db, path) = open_web("telegram-merge").await;
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let student_id = web.student.id;
        db.create_session(-1, "hash", now, now + TimeDelta::days(30))
            .await
            .unwrap();
        db.create_web_login("web-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.set_user_timezone(-1, "Asia/Vladivostok").await.unwrap();
        // Чек, загруженный web-аккаунтом, должен пережить привязку.
        let payment = db
            .add_payment(student_id, None, None, 1, 1000, now.date_naive(), now)
            .await
            .unwrap();
        let receipt = db
            .add_receipt(
                payment.id,
                "web-check.png",
                "чек.png",
                "image/png",
                1024,
                ReceiptRole::Student,
                -1,
                now,
            )
            .await
            .unwrap();

        let tg = user(42, Some("masha"), "Маша TG");
        assert_eq!(
            db.accept_telegram_link("link-token", &tg, now).await.unwrap(),
            Ok(())
        );

        // Строка ученика та же, но уже у Telegram id.
        let student = db.student_by_user_id(42).await.unwrap().unwrap();
        assert_eq!(student.id, student_id);
        assert_eq!(student.user_id, 42);
        assert!(db.user_by_id(-1).await.unwrap().is_none());
        let tg_user = db.user_by_id(42).await.unwrap().unwrap();
        assert_eq!(tg_user.name, "Маша TG");
        assert_eq!(tg_user.username.as_deref(), Some("masha"));

        // Логин и пароль сохранены; сессия и одноразовые ссылки входа — у нового id.
        let (user_id, hash, _) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_id, 42);
        assert!(web_account::verify_password(&web.password, &hash));
        assert_eq!(db.session_user("hash", now).await.unwrap(), Some(42));
        let receipt = db.receipt_by_id(receipt.id).await.unwrap().unwrap();
        assert_eq!(receipt.uploader_id, 42);
        assert_eq!(receipt.path, "web-check.png");

        // Часовой пояс web-аккаунта пережил привязку и обновляется у нового id.
        assert_eq!(
            db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Vladivostok")
        );
        db.set_user_timezone(42, "Asia/Yekaterinburg").await.unwrap();
        assert_eq!(
            db.user_timezone(42).await.unwrap().as_deref(),
            Some("Asia/Yekaterinburg")
        );
        assert_eq!(
            db.take_web_login("web-token", now).await.unwrap(),
            Err(WebLoginError::NotFound)
        );
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM telegram_links WHERE token = 'link-token'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_some());

        // Повторная привязка уже использованного токена.
        assert_eq!(
            db.accept_telegram_link("link-token", &user(43, None, "Другой"), now)
                .await
                .unwrap(),
            Err(TelegramLinkError::Used)
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn merge_keeps_credential_owner() {
        let (db, path) = test_db("telegram-merge-pin").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        let web = db
            .scoped(1)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();

        assert_eq!(
            db.accept_telegram_link("link-token", &user(42, Some("masha"), "Маша TG"), now)
                .await
                .unwrap(),
            Ok(())
        );
        let (user_id, _, pin) = db
            .web_account_by_login(&web.login)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(user_id, 42);
        assert_eq!(pin, Some(1));
        assert_eq!(
            db.student_by_user_id(42).await.unwrap().unwrap().id,
            web.student.id
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Второе членство появилось после выдачи ссылки: глобальное слияние
    /// отказывает, токен остаётся целым, аккаунт не переезжает.
    #[tokio::test]
    async fn merge_refuses_second_membership_after_issue() {
        let (db, path) = test_db("telegram-merge-late-member").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let web = db
            .scoped(1)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        db.scoped(1)
            .create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        let link_pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM telegram_links WHERE token = 'link-token'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(link_pin, Some(1));

        // Неактивное членство во втором кабинете тоже источник происхождения:
        // переносить его глобальным слиянием нельзя.
        db.scoped(2)
            .add_student(web.student.user_id, "Маша", None)
            .await
            .unwrap();
        db.scoped(2)
            .deactivate_student(web.student.user_id)
            .await
            .unwrap();

        assert_eq!(
            db.accept_telegram_link("link-token", &user(42, Some("masha"), "Маша TG"), now)
                .await
                .unwrap(),
            Err(TelegramLinkError::Shared)
        );
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM telegram_links WHERE token = 'link-token'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_none());
        assert!(db.user_by_id(42).await.unwrap().is_none());
        assert!(db
            .scoped(1)
            .student_by_user_id(-1)
            .await
            .unwrap()
            .is_some());
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Ссылка выдана не тем кабинетом, в котором состоит аккаунт, и прежняя
    /// ссылка без привязки в базе с несколькими кабинетами: обе отказывают, не
    /// тратя токен.
    #[tokio::test]
    async fn merge_refuses_link_without_matching_pin() {
        let (db, path) = test_db("telegram-merge-wrong-pin").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.scoped(1)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);

        db.scoped(2)
            .create_telegram_link("wrong-pin", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.create_telegram_link("no-pin", -1, now, web_login::expires_at(now))
            .await
            .unwrap();

        for token in ["wrong-pin", "no-pin"] {
            assert_eq!(
                db.accept_telegram_link(token, &user(42, Some("masha"), "Маша TG"), now)
                    .await
                    .unwrap(),
                Err(TelegramLinkError::Shared),
                "{token}"
            );
            let used_at: Option<DateTime<Utc>> =
                sqlx::query_scalar("SELECT used_at FROM telegram_links WHERE token = ?")
                    .bind(token)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert!(used_at.is_none(), "{token}");
        }
        assert!(db.user_by_id(42).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn merge_keeps_tg_timezone_when_set() {
        let (db, path) = open_web("telegram-merge-tz").await;
        db.create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        db.set_user_timezone(-1, "Asia/Vladivostok").await.unwrap();

        // У Telegram id уже своя зона: привязка её не перезаписывает.
        let tg = user(42, Some("masha"), "Маша TG");
        db.upsert_user(&tg).await.unwrap();
        db.set_user_timezone(42, "Europe/Moscow").await.unwrap();

        let now = Utc::now().trunc_subsecs(0);
        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        assert_eq!(
            db.accept_telegram_link("link-token", &tg, now).await.unwrap(),
            Ok(())
        );
        assert_eq!(
            db.user_timezone(42).await.unwrap().as_deref(),
            Some("Europe/Moscow")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn merge_refuses_registered_tg() {
        let (db, path) = open_web("telegram-merge-taken").await;
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();

        // Активный и неактивный ученик 42/43: любая строка блокирует.
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        db.add_student(42, "Иван", None).await.unwrap();
        db.upsert_user(&user(43, None, "Пётр")).await.unwrap();
        db.add_student(43, "Пётр", None).await.unwrap();
        db.deactivate_student(43).await.unwrap();

        // Активный и неактивный родитель 44/45: тоже блокируют.
        for (id, active) in [(44, 1), (45, 0)] {
            db.upsert_user(&user(id, None, "Родитель")).await.unwrap();
            sqlx::query(
                "INSERT INTO parents (user_id, name, active, created_at) VALUES (?, ?, ?, ?)",
            )
            .bind(id)
            .bind("Родитель")
            .bind(active)
            .bind(now)
            .execute(&db.pool)
            .await
            .unwrap();
        }

        for id in [42, 43, 44, 45] {
            assert_eq!(
                db.accept_telegram_link("link-token", &user(id, None, "Занято"), now)
                    .await
                    .unwrap(),
                Err(TelegramLinkError::AlreadyRegistered),
                "id {id}"
            );
        }

        // Защитная проверка web_accounts у положительного id.
        db.upsert_user(&user(46, None, "Вход")).await.unwrap();
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (?, ?, ?, ?)",
        )
        .bind(46)
        .bind("79990000046")
        .bind("hash")
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            db.accept_telegram_link("link-token", &user(46, None, "Вход"), now)
                .await
                .unwrap(),
            Err(TelegramLinkError::AlreadyRegistered)
        );

        // Отказы не тронули web-строки и не потратили токен.
        assert!(db.student_by_user_id(-1).await.unwrap().is_some());
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );
        assert_eq!(
            db.accept_telegram_link("link-token", &user(100, None, "Маша TG"), now)
                .await
                .unwrap(),
            Ok(())
        );
        assert_eq!(
            db.student_by_user_id(100).await.unwrap().unwrap().id,
            web.student.id
        );
        assert!(db.user_by_id(-1).await.unwrap().is_none());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn merge_parent_keeps_children() {
        let (db, path) = open_web("telegram-merge-parent").await;
        let parent = db
            .create_web_parent("Ольга", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        db.upsert_user(&user(7, None, "Маша")).await.unwrap();
        let student = db.add_student(7, "Маша", None).await.unwrap();
        db.link_child(parent.parent.id, student.id).await.unwrap();

        let now = Utc::now().trunc_subsecs(0);
        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        assert_eq!(
            db.accept_telegram_link("link-token", &user(42, None, "Ольга TG"), now)
                .await
                .unwrap(),
            Ok(())
        );

        // Связка родитель-ученик смотрит на id, поэтому переживает смену user_id.
        let moved = db.parent_by_user_id(42).await.unwrap().unwrap();
        assert_eq!(moved.id, parent.parent.id);
        assert!(moved.active);
        let children = db.children_of_parent(moved.id).await.unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].id, student.id);
        assert_eq!(
            db.login_by_user_id(42).await.unwrap().as_deref(),
            Some("79991234567")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn merge_second_link_to_merged_account_is_not_found() {
        let (db, path) = open_web("telegram-merge-second-link").await;
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = web_login::expires_at(now);
        db.create_telegram_link("link-one", -1, now, expires)
            .await
            .unwrap();
        db.create_telegram_link("link-two", -1, now, expires)
            .await
            .unwrap();

        // Первая ссылка переносит аккаунт на Telegram id 42.
        assert_eq!(
            db.accept_telegram_link("link-one", &user(42, Some("masha"), "Маша TG"), now)
                .await
                .unwrap(),
            Ok(())
        );

        // Вторая ссылка ещё валидна, но web-аккаунта уже нет: отказ вместо
        // сиротской строки users(43) и ложного «Готово».
        assert_eq!(
            db.accept_telegram_link("link-two", &user(43, None, "Другой"), now)
                .await
                .unwrap(),
            Err(TelegramLinkError::NotFound)
        );
        assert!(db.user_by_id(43).await.unwrap().is_none());

        // Токен не потрачен: отказ откатил транзакцию.
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM telegram_links WHERE token = 'link-two'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_none());

        // Объединённый аккаунт не тронут.
        let student = db.student_by_user_id(42).await.unwrap().unwrap();
        assert_eq!(student.id, web.student.id);
        assert_eq!(
            db.login_by_user_id(42).await.unwrap().as_deref(),
            Some("79991234567")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn link_transfers_role_and_linked_student_cannot_become_parent() {
        let (db, path) = open_web("telegram-role").await;
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        assert_eq!(
            db.accept_telegram_link("link-token", &user(42, Some("masha"), "Маша TG"), now)
                .await
                .unwrap(),
            Ok(())
        );

        // Роль переехала вместе с учеником, а не осталась у удалённой web-строки.
        assert_eq!(
            db.user_role(42).await.unwrap().unwrap().role,
            Some(AccountRole::Student)
        );
        assert_eq!(
            db.student_by_user_id(42).await.unwrap().unwrap().id,
            web.student.id
        );

        // Связанный ученик не может стать родителем: приглашение не тратится.
        let token = crate::invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            now,
            now + TimeDelta::days(7),
        )
        .await
        .unwrap();
        assert_eq!(
            db.accept_parent_invite(&token, 42, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::AlreadyStudent
        );
        assert!(db.parent_by_user_id(42).await.unwrap().is_none());
        let used_by: Option<i64> =
            sqlx::query_scalar("SELECT used_by FROM invites WHERE token = ?")
                .bind(&token)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(used_by, None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn link_refuses_tutor_and_occupied_roles_without_consuming_token() {
        let (db, path) = open_web("telegram-occupied").await;
        let web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);

        // Кабинет репетитора из bootstrap, чужая роль и старая неоднозначная пара.
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Отец")).await.unwrap();
        sqlx::query("UPDATE users SET role = 'parent' WHERE id = 42")
            .execute(&db.pool)
            .await
            .unwrap();
        db.upsert_user(&user(43, None, "Оба")).await.unwrap();
        sqlx::query("UPDATE users SET legacy_ambiguous = 1 WHERE id = 43")
            .execute(&db.pool)
            .await
            .unwrap();

        db.create_telegram_link("link-token", -1, now, web_login::expires_at(now))
            .await
            .unwrap();
        for id in [1, 42, 43] {
            assert_eq!(
                db.accept_telegram_link("link-token", &user(id, None, "Занято"), now)
                    .await
                    .unwrap(),
                Err(TelegramLinkError::AlreadyRegistered),
                "id {id}"
            );
        }

        // Отказы не потратили токен и не тронули web-аккаунт или кабинет.
        let used_at: Option<DateTime<Utc>> =
            sqlx::query_scalar("SELECT used_at FROM telegram_links WHERE token = 'link-token'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert!(used_at.is_none());
        assert!(db.user_by_id(-1).await.unwrap().is_some());
        assert_eq!(
            db.student_by_user_id(-1).await.unwrap().unwrap().id,
            web.student.id
        );
        assert_eq!(
            db.user_role(1).await.unwrap().unwrap().role,
            Some(AccountRole::Tutor)
        );
        assert!(db.student_by_user_id(1).await.unwrap().is_none());

        // Освободившийся id принимает ссылку тем же токеном и забирает роль.
        assert_eq!(
            db.accept_telegram_link("link-token", &user(100, None, "Маша TG"), now)
                .await
                .unwrap(),
            Ok(())
        );
        assert_eq!(
            db.student_by_user_id(100).await.unwrap().unwrap().id,
            web.student.id
        );
        assert_eq!(
            db.user_role(100).await.unwrap().unwrap().role,
            Some(AccountRole::Student)
        );
        assert!(db.user_by_id(-1).await.unwrap().is_none());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn throttle_window_pruning_and_retry() {
        let (db, path) = open_web("throttle").await;
        let now = Utc::now().trunc_subsecs(0);
        let key = "ip:203.0.113.7";

        // Строки старше окна проверка удаляет: они не блокируют.
        for _ in 0..5 {
            db.throttle_record(key, now - TimeDelta::minutes(16))
                .await
                .unwrap();
        }
        assert_eq!(db.throttle_check(key, 5, now).await.unwrap(), None);

        // Пять свежих попыток: ждать до конца окна от самой старой.
        for _ in 0..5 {
            db.throttle_record(key, now).await.unwrap();
        }
        assert_eq!(db.throttle_check(key, 5, now).await.unwrap(), Some(900));
        // Через 10 минут до выхода самой старой строки из окна остаётся 5 минут.
        assert_eq!(
            db.throttle_check(key, 5, now + TimeDelta::minutes(10))
                .await
                .unwrap(),
            Some(300)
        );

        // Очистка снимает блокировку и не трогает другие ключи.
        let other = "login:79991234567";
        db.throttle_record(other, now).await.unwrap();
        db.throttle_clear(key).await.unwrap();
        assert_eq!(db.throttle_check(key, 5, now).await.unwrap(), None);
        assert_eq!(db.throttle_check(other, 1, now).await.unwrap(), Some(900));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lessons_table_maps_to_model() {
        use crate::models::{Lesson, LessonStatus};
        use chrono::{TimeZone, Utc};

        let path = std::env::temp_dir().join(format!("bot-test-lessons-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();

        // Методов для уроков ещё нет, поэтому вставляем напрямую.
        let starts_at = Utc.with_ymd_and_hms(2026, 10, 22, 13, 0, 0).unwrap();
        let ends_at = Utc.with_ymd_and_hms(2026, 10, 22, 14, 0, 0).unwrap();
        sqlx::query("INSERT INTO lessons (student_id, starts_at, ends_at) VALUES (?, ?, ?)")
            .bind(ivan.id)
            .bind(starts_at)
            .bind(ends_at)
            .execute(&db.pool)
            .await
            .unwrap();

        // Значения по умолчанию: разовый, активный, без напоминания.
        let lesson = sqlx::query_as::<_, Lesson>(
            "SELECT id, student_id, group_id, starts_at, ends_at, series_id, status, reminded FROM lessons",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(lesson.student_id, Some(ivan.id));
        assert_eq!(lesson.group_id, None);
        assert_eq!(lesson.starts_at, starts_at);
        assert_eq!(lesson.ends_at, ends_at);
        assert_eq!(lesson.series_id, None);
        assert_eq!(lesson.status, LessonStatus::Active);
        assert!(!lesson.reminded);

        // Новый столбец срока ДЗ по умолчанию NULL.
        let due: Option<DateTime<Utc>> = sqlx::query_scalar("SELECT homework_due FROM lessons")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(due, None);

        // Ограничения схемы: неизвестный статус и конец раньше начала.
        let bad_status = sqlx::query(
            "INSERT INTO lessons (student_id, starts_at, ends_at, status) VALUES (?, ?, ?, 'done')",
        )
        .bind(ivan.id)
        .bind(starts_at)
        .bind(ends_at)
        .execute(&db.pool)
        .await;
        assert!(bad_status.is_err());
        let reversed =
            sqlx::query("INSERT INTO lessons (student_id, starts_at, ends_at) VALUES (?, ?, ?)")
                .bind(ivan.id)
                .bind(ends_at)
                .bind(starts_at)
                .execute(&db.pool)
                .await;
        assert!(reversed.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Урок 2026-11-03 с часа `start` до `end` по UTC.
    fn at(start: u32, end: u32) -> UtcInterval {
        use chrono::TimeZone;
        Interval::new(
            Utc.with_ymd_and_hms(2026, 11, 3, start, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, 3, end, 0, 0).unwrap(),
        )
    }

    /// Прежний вход без владельца закрепляется только за однозначным
    /// кабинетом; спорная строка остаётся NULL и закрыта для входа.
    #[tokio::test]
    async fn migration_pins_legacy_web_accounts_to_unique_owner() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-web-accounts-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations")
            .run_to(20261210000006, &pool)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Первый')",
            "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Второй')",
            "INSERT INTO users (id, username, name) VALUES (10, NULL, 'Один')",
            "INSERT INTO users (id, username, name) VALUES (11, NULL, 'Два')",
            "INSERT INTO users (id, username, name) VALUES (12, NULL, 'Без строк')",
            "INSERT INTO tutors (id, name, created_at) VALUES (1, 'Первый', '2026-12-01T00:00:00Z')",
            "INSERT INTO tutors (id, name, created_at) VALUES (2, 'Второй', '2026-12-01T00:00:00Z')",
            "INSERT INTO students (user_id, name, owner_id) VALUES (10, 'Один', 1)",
            "INSERT INTO students (user_id, name, owner_id) VALUES (11, 'Два', 1)",
            "INSERT INTO students (user_id, name, owner_id) VALUES (11, 'Два', 2)",
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (10, '79990000010', 'hash', '2026-12-01T00:00:00Z')",
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (11, '79990000011', 'hash', '2026-12-01T00:00:00Z')",
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (12, '79990000012', 'hash', '2026-12-01T00:00:00Z')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        for (user_id, expected) in [(10, Some(1)), (11, None), (12, None)] {
            let pinned: Option<i64> =
                sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                    .bind(user_id)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(pinned, expected, "user {user_id}");
        }
        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_keeps_lessons_and_links() {
        let path =
            std::env::temp_dir().join(format!("bot-test-migration-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема до групп.
        sqlx::migrate!("./migrations")
            .run_to(20261025000000, &pool)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Иван')",
            "INSERT INTO students (id, user_id, name) VALUES (3, 1, 'Иван')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        for (id, iv, status) in [(7, at(10, 11), "active"), (9, at(12, 13), "cancelled")] {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, starts_at, ends_at, series_id, status)
                 VALUES (?, 3, ?, ?, 7, ?)",
            )
            .bind(id)
            .bind(iv.start)
            .bind(iv.end)
            .bind(status)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO reminders_sent (lesson_id, minutes_before) VALUES (7, 60)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO materials (lesson_id, kind, text, created_at)
             VALUES (9, 'text', 'Повторить дроби', ?)",
        )
        .bind(at(9, 10).start)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, expires_at) VALUES (1, 9, ?)",
        )
        .bind(at(20, 21).end)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        let rows = sqlx::query_as::<_, (i64, Option<i64>, Option<i64>, Option<i64>, String)>(
            "SELECT id, student_id, group_id, series_id, status FROM lessons ORDER BY id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            [
                (7, Some(3), None, Some(7), "active".to_string()),
                (9, Some(3), None, Some(7), "cancelled".to_string()),
            ]
        );
        let l = db.lesson(7).await.unwrap().unwrap();
        assert_eq!(l.starts_at, at(10, 11).start);
        assert_eq!(l.title, "Иван");
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM reminders_sent WHERE lesson_id = 7")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        let m = db.materials(9).await.unwrap();
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].text.as_deref(), Some("Повторить дроби"));
        assert_eq!(
            db.draft(1, at(10, 11).start).await.unwrap(),
            Some((9, DraftKind::Materials))
        );
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        let idx: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'lessons_starts_at'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(idx, 1);
        let orphan = sqlx::query(
            "INSERT INTO materials (lesson_id, kind, text, created_at) VALUES (999, 'text', 'x', ?)",
        )
        .bind(at(9, 10).start)
        .execute(&db.pool)
        .await;
        assert!(orphan.is_err());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_keeps_drafts_and_widens_kind() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-homework-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема до таблиц ДЗ: у черновиков уже есть вид materials/link.
        sqlx::migrate!("./migrations")
            .run_to(20261030000000, &pool)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Иван')",
            "INSERT INTO students (id, user_id, name) VALUES (3, 1, 'Иван')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status)
             VALUES (7, 3, ?, ?, 'active')",
        )
        .bind(at(10, 11).start)
        .bind(at(10, 11).end)
        .execute(&pool)
        .await
        .unwrap();
        for sql in [
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (1, 7, 'materials', ?)",
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (2, 7, 'link', ?)",
        ] {
            sqlx::query(sql)
                .bind(at(20, 21).end)
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        // Черновики пережили пересборку таблицы.
        assert_eq!(
            db.draft(1, at(10, 11).start).await.unwrap(),
            Some((7, DraftKind::Materials))
        );
        assert_eq!(
            db.draft(2, at(10, 11).start).await.unwrap(),
            Some((7, DraftKind::Link))
        );
        // Новые виды проходят расширенный CHECK, неизвестный — нет.
        for sql in [
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (3, 7, 'homework', ?)",
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (4, 7, 'submission', ?)",
        ] {
            sqlx::query(sql)
                .bind(at(20, 21).end)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let bogus = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (5, 7, 'bogus', ?)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await;
        assert!(bogus.is_err());
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        // Сироты в новых таблицах запрещены.
        let orphan = sqlx::query(
            "INSERT INTO homework (lesson_id, kind, text, created_at) VALUES (999, 'text', 'x', ?)",
        )
        .bind(at(9, 10).start)
        .execute(&db.pool)
        .await;
        assert!(orphan.is_err());
        for sql in [
            "INSERT INTO homework_works (lesson_id, student_id, kind, text, created_at)
             VALUES (999, 3, 'text', 'x', ?)",
            "INSERT INTO homework_works (lesson_id, student_id, kind, text, created_at)
             VALUES (7, 999, 'text', 'x', ?)",
        ] {
            let orphan = sqlx::query(sql)
                .bind(at(9, 10).start)
                .execute(&db.pool)
                .await;
            assert!(orphan.is_err());
        }
        // Индексы на месте.
        for name in ["homework_lesson", "homework_works_lesson_student"] {
            let idx: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?",
            )
            .bind(name)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(idx, 1);
        }
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_keeps_drafts_and_adds_duration_kind() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-duration-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема прямо до вида duration: все четыре прежних вида черновиков уже есть.
        sqlx::migrate!("./migrations")
            .run_to(20261202000001, &pool)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Иван')",
            "INSERT INTO students (id, user_id, name) VALUES (3, 1, 'Иван')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status)
             VALUES (7, 3, ?, ?, 'active')",
        )
        .bind(at(10, 11).start)
        .bind(at(10, 11).end)
        .execute(&pool)
        .await
        .unwrap();
        for (user_id, kind) in [
            (1, "materials"),
            (2, "link"),
            (3, "homework"),
            (4, "submission"),
        ] {
            sqlx::query(
                "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
                 VALUES (?, 7, ?, ?)",
            )
            .bind(user_id)
            .bind(kind)
            .bind(at(20, 21).end)
            .execute(&pool)
            .await
            .unwrap();
        }
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        // Черновики всех прежних видов пережили пересборку таблицы.
        for (user_id, kind) in [
            (1, DraftKind::Materials),
            (2, DraftKind::Link),
            (3, DraftKind::Homework),
            (4, DraftKind::Submission),
        ] {
            assert_eq!(
                db.draft(user_id, at(10, 11).start).await.unwrap(),
                Some((7, kind))
            );
        }
        // Новый вид проходит расширенный CHECK, неизвестный — нет.
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (5, 7, 'duration', ?)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            db.draft(5, at(10, 11).start).await.unwrap(),
            Some((7, DraftKind::Duration))
        );
        let bogus = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (6, 7, 'bogus', ?)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await;
        assert!(bogus.is_err());
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        // Сирота с несуществующим уроком запрещена внешним ключом.
        let orphan = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (7, 999, 'duration', ?)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await;
        assert!(orphan.is_err());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_keeps_drafts_and_adds_boardlink_kind() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-board-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема прямо до ссылки на доску: черновик с owner_id уже есть, вида boardlink — нет.
        sqlx::migrate!("./migrations")
            .run_to(20261210000000, &pool)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Иван')",
            "INSERT INTO tutors (id, name, created_at) VALUES (1, 'Иван', '2026-11-01T00:00:00Z')",
            "INSERT INTO students (id, user_id, name) VALUES (3, 1, 'Иван')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status)
             VALUES (7, 3, ?, ?, 'active')",
        )
        .bind(at(10, 11).start)
        .bind(at(10, 11).end)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at, owner_id)
             VALUES (2, 7, 'link', ?, 1)",
        )
        .bind(at(20, 21).end)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        // Черновик пережил пересборку таблицы вместе с owner_id.
        let kept: (String, Option<i64>) =
            sqlx::query_as("SELECT kind, owner_id FROM material_drafts WHERE user_id = 2")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(kept, ("link".to_string(), Some(1)));
        // Новый вид проходит расширенный CHECK, неизвестный — нет.
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at, owner_id)
             VALUES (5, 7, 'boardlink', ?, 1)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            db.draft(5, at(10, 11).start).await.unwrap(),
            Some((7, DraftKind::BoardLink))
        );
        let bogus = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (6, 7, 'bogus', ?)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await;
        assert!(bogus.is_err());
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        // Сирота с несуществующим уроком запрещена внешним ключом.
        let orphan = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (7, 999, 'boardlink', ?)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await;
        assert!(orphan.is_err());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_settings_migration_preserves_legacy_row() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-payment-settings-legacy-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема прямо перед переносом реквизитов на кабинет.
        sqlx::migrate!("./migrations")
            .run_to(20261210000004, &pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO payment_settings (id, phone, qr_path, qr_filename, qr_mime, qr_size)
             VALUES (1, '+70000000000', 'rand', 'qr.png', 'image/png', 2048)",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        // Строка переживает пересборку: id, телефон, QR и владелец (пока NULL).
        let row: (i64, Option<i64>, Option<String>, Option<String>, Option<String>,
            Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT id, owner_id, phone, qr_path, qr_filename, qr_mime, qr_size
             FROM payment_settings",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            row,
            (
                1,
                None,
                Some("+70000000000".to_string()),
                Some("rand".to_string()),
                Some("qr.png".to_string()),
                Some("image/png".to_string()),
                Some(2048),
            )
        );
        let normalize = |ddl: &str| ddl.split_whitespace().collect::<Vec<_>>().join(" ");
        let ddl: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'payment_settings'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(
            normalize(&ddl).contains("owner_id INTEGER UNIQUE REFERENCES tutors (id)"),
            "{ddl}"
        );
        assert!(!normalize(&ddl).contains("CHECK (id = 1)"), "{ddl}");
        let index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'payment_settings_legacy_single'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(index, 1);
        let settings = db.payment_settings().await.unwrap();
        assert_eq!(settings.phone.as_deref(), Some("+70000000000"));
        assert_eq!(settings.qr_path.as_deref(), Some("rand"));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payment_settings_migration_rollback_keeps_legacy() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-payment-settings-rollback-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations")
            .run_to(20261210000004, &pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO payment_settings (id, phone, qr_path, qr_filename, qr_mime, qr_size)
             VALUES (1, '+70000000000', 'rand', 'qr.png', 'image/png', 2048)",
        )
        .execute(&pool)
        .await
        .unwrap();

        // Миграция целиком в транзакции: откат возвращает старую таблицу.
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(include_str!(
            "../migrations/20261210000005_payment_settings_per_tutor.sql"
        ).to_string()))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();

        let normalize = |ddl: &str| ddl.split_whitespace().collect::<Vec<_>>().join(" ");
        let ddl: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'payment_settings'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(normalize(&ddl).contains("CHECK (id = 1)"), "{ddl}");
        let row: (i64, Option<String>) =
            sqlx::query_as("SELECT id, phone FROM payment_settings")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row, (1, Some("+70000000000".to_string())));
        let index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'payment_settings_legacy_single'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(index, 0);

        // Настоящий мигратор применяет файл и переносит строку.
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let ddl: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'payment_settings'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!normalize(&ddl).contains("CHECK (id = 1)"), "{ddl}");
        let row: (i64, Option<i64>, Option<String>) =
            sqlx::query_as("SELECT id, owner_id, phone FROM payment_settings")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(row, (1, None, Some("+70000000000".to_string())));
        let index: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master
             WHERE type = 'index' AND name = 'payment_settings_legacy_single'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(index, 1);

        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_keeps_homework_and_adds_board_kind() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-board-homework-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема прямо перед «ДЗ на доске»: owner_id у задания уже есть, вида board — нет.
        sqlx::migrate!("./migrations")
            .run_to(20261210000001, &pool)
            .await
            .unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Иван')",
            "INSERT INTO tutors (id, name, created_at) VALUES (1, 'Иван', '2026-11-01T00:00:00Z')",
            "INSERT INTO students (id, user_id, name) VALUES (3, 1, 'Иван')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (7, 3, ?, ?, 'active', 1)",
        )
        .bind(at(10, 11).start)
        .bind(at(10, 11).end)
        .execute(&pool)
        .await
        .unwrap();
        for (id, kind, file_id, text) in [
            (1, "text", None, Some("Читать гл. 1")),
            (2, "document", Some("FILE"), Some("ДЗ")),
        ] {
            sqlx::query(
                "INSERT INTO homework (id, lesson_id, kind, file_id, text, created_at, owner_id)
                 VALUES (?, 7, ?, ?, ?, ?, 1)",
            )
            .bind(id)
            .bind(kind)
            .bind(file_id)
            .bind(text)
            .bind(at(10, 11).start)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at, owner_id)
             VALUES (2, 7, 'boardlink', ?, 1)",
        )
        .bind(at(20, 21).end)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        // Оба задания пережили пересборку таблицы вместе с owner_id.
        let kept: Vec<(i64, String, Option<String>, Option<i64>)> =
            sqlx::query_as("SELECT id, kind, file_id, owner_id FROM homework ORDER BY id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(
            kept,
            vec![
                (1, "text".to_string(), None, Some(1)),
                (
                    2,
                    "document".to_string(),
                    Some("FILE".to_string()),
                    Some(1)
                ),
            ]
        );
        // Индексы задания восстановлены после переименования.
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index'
             AND name IN ('homework_lesson', 'homework_owner') ORDER BY name",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(indexes, ["homework_lesson", "homework_owner"]);
        // Задание на доске без файла сохраняется и читается как Board.
        db.add_homework(
            7,
            MaterialKind::Board,
            None,
            Some("Сделать на доске"),
            at(10, 11).start,
        )
        .await
        .unwrap();
        assert_eq!(
            db.homework(7).await.unwrap().last().unwrap().kind,
            MaterialKind::Board
        );
        assert_eq!(db.board_homework_count(7).await.unwrap(), 1);
        // Пустое описание и файл у «на доске» запрещены CHECK.
        let blank = sqlx::query(
            "INSERT INTO homework (lesson_id, kind, text, created_at)
             VALUES (7, 'board', '   ', ?)",
        )
        .bind(at(10, 11).start)
        .execute(&db.pool)
        .await;
        assert!(blank.is_err());
        let with_file = sqlx::query(
            "INSERT INTO homework (lesson_id, kind, file_id, text, created_at)
             VALUES (7, 'board', 'FILE', 'Доска', ?)",
        )
        .bind(at(10, 11).start)
        .execute(&db.pool)
        .await;
        assert!(with_file.is_err());
        // Черновик boardlink пережил пересборку, board — новый вид.
        assert_eq!(
            db.draft(2, at(10, 11).start).await.unwrap(),
            Some((7, DraftKind::BoardLink))
        );
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at, owner_id)
             VALUES (5, 7, 'board', ?, 1)",
        )
        .bind(at(20, 21).end)
        .execute(&db.pool)
        .await
        .unwrap();
        assert_eq!(
            db.draft(5, at(10, 11).start).await.unwrap(),
            Some((7, DraftKind::Board))
        );
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_parent_accounts_on_existing_db() {
        use chrono::{TimeDelta, TimeZone};

        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-parents-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема до родительских аккаунтов (payments включительно).
        sqlx::migrate!("./migrations")
            .run_to(20261130000001, &pool)
            .await
            .unwrap();
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 10, 0, 0).unwrap();
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Иван')",
            "INSERT INTO students (id, user_id, name) VALUES (3, 1, 'Иван')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO invites (token, name, created_at, expires_at) VALUES ('old', 'Маша', ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(7))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO lessons (id, student_id, starts_at, ends_at) VALUES (7, 3, ?, ?)")
            .bind(now)
            .bind(now + TimeDelta::hours(1))
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO homework_works (lesson_id, student_id, kind, text, created_at)
             VALUES (7, 3, 'text', 'Решение', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        // Старые строки получили значения по умолчанию.
        assert_eq!(
            db.invite_by_token("old").await.unwrap().unwrap().kind,
            InviteKind::Student
        );
        assert_eq!(db.lesson(7).await.unwrap().unwrap().attendance, None);
        let works = db.works(7).await.unwrap();
        assert_eq!(works.len(), 1);
        assert_eq!(works[0].comment, None);

        // Новые таблицы на месте и пусты.
        assert!(db.active_parents().await.unwrap().is_empty());
        let n: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM student_comments")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());

        // CHECK новых колонок: неизвестные значения не сохраняются.
        let bad_kind = sqlx::query(
            "INSERT INTO invites (token, name, kind, created_at, expires_at)
             VALUES ('bad', 'X', 'teacher', ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(7))
        .execute(&db.pool)
        .await;
        assert!(bad_kind.is_err());
        let bad_mark = sqlx::query("UPDATE lessons SET attendance = 'late' WHERE id = 7")
            .execute(&db.pool)
            .await;
        assert!(bad_mark.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// База со всеми миграциями до владельцев и по одной строке в каждой
    /// таблице схемы. Возвращает открытую базу, путь и счётчики строк до старта.
    async fn legacy_db(name: &str) -> (Db, std::path::PathBuf, Vec<i64>) {
        use chrono::{TimeDelta, TimeZone};

        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-owners-{name}-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема до миграции владельцев: 29 таблиц подрядчика и семь общих.
        sqlx::migrate!("./migrations")
            .run_to(20261207000001, &pool)
            .await
            .unwrap();

        let now = Utc.with_ymd_and_hms(2026, 11, 3, 10, 0, 0).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 12, 10).unwrap();

        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, 'tutor', 'Репетитор')",
            "INSERT INTO users (id, username, name) VALUES (2, 'student', 'Иван')",
            "INSERT INTO users (id, username, name) VALUES (3, 'parent', 'Ольга')",
            "INSERT INTO users (id, username, name) VALUES (-4, 'web', 'Веб')",
            "INSERT INTO students (id, user_id, name) VALUES (10, 2, 'Иван')",
            "INSERT INTO groups (id, name) VALUES (100, 'Group A')",
            "INSERT INTO group_members (group_id, student_id) VALUES (100, 10)",
            "INSERT INTO app_settings (id, digest_time, timezone, work_start, work_end,
                 step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
                 homework_reminder_hours)
             VALUES (1, '20:00', 'Europe/Moscow', '09:00', '21:00', 30, 60,
                 '5,30,1440', '1,3', '3,24')",
            "INSERT INTO payment_settings (id, phone) VALUES (1, '+70000000000')",
            "INSERT INTO releases_sent (id) VALUES ('2026-10-28')",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO parents (id, user_id, name, created_at) VALUES (20, 3, 'Ольга', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO parent_students (parent_id, student_id) VALUES (20, 10)")
            .execute(&pool)
            .await
            .unwrap();
        for (lesson, student, group) in [(200, Some(10), None), (201, None, Some(100))] {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, group_id, starts_at, ends_at)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(lesson)
            .bind(student)
            .bind(group)
            .bind(now)
            .bind(now + TimeDelta::hours(1))
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("INSERT INTO reminders_sent (lesson_id, minutes_before) VALUES (200, 60)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO materials (lesson_id, kind, text, created_at)
             VALUES (200, 'text', 'Повторить дроби', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (2, 200, 'materials', ?)",
        )
        .bind(now + TimeDelta::hours(1))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO homework (lesson_id, kind, text, created_at)
             VALUES (200, 'text', 'Задачи', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO homework_works (lesson_id, student_id, kind, text, created_at)
             VALUES (200, 10, 'text', 'Решение', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at)
             VALUES (200, 10, ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO homework_reminders_sent (lesson_id, student_id, hours_before)
             VALUES (200, 10, 24)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO homework_overdue_sent (lesson_id, sent_at) VALUES (200, ?)")
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO invites (token, name, kind, created_at, expires_at)
             VALUES ('legacy', 'Маша', 'student', ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(7))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tests (id, title, json, answers, allow_retakes, created_at)
             VALUES (300, 'Тест', '{\"v\":1}', '{\"q1\":\"a\"}', 0, ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO test_assignments (id, test_id, student_id, lesson_id, json, answers,
                 created_at)
             VALUES (400, 300, 10, 200, '{\"v\":1}', '{\"q1\":\"a\"}', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO test_submissions (id, assignment_id, answers, status, submitted_at)
             VALUES (500, 400, '{}', 'submitted', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO test_uploads (id, assignment_id, question, filename, mime, size, path,
                 created_at)
             VALUES (600, 400, 'q1', 'a.png', 'image/png', 1, 'rnd', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO payments (id, student_id, lessons, amount, due, created_at)
             VALUES (700, 10, 4, 8000, ?, ?)",
        )
        .bind(due)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO payment_receipts (id, payment_id, path, filename, mime, size,
                 uploader_role, uploader_id, created_at)
             VALUES (800, 700, 'rnd', 'r.png', 'image/png', 1, 'student', 2, ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO payment_consumptions (id, payment_id, lesson_id, student_id, delta,
                 reason, created_at)
             VALUES (900, 700, 200, 10, -1, 'attended', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO payment_reminders_sent (payment_id, days_before) VALUES (700, 3)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO lesson_warnings (lesson_id, student_id, warned_at) VALUES (200, 10, ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO student_comments (id, student_id, text, created_at)
             VALUES (1000, 10, 'Внимательно', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO digests_sent (day) VALUES (?)")
            .bind(day)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sessions (token_hash, user_id, created_at, expires_at)
             VALUES ('hash-1', 1, ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(30))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO web_logins (token, user_id, created_at, expires_at)
             VALUES ('wtok', 1, ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::minutes(10))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (-4, 'login', 'hash', ?)",
        )
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO devices (token, user_id, created_at, updated_at)
             VALUES ('fcm-1', 1, ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO telegram_links (token, user_id, created_at, expires_at)
             VALUES ('tltok', -4, ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::minutes(10))
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO login_attempts (key, at) VALUES ('ip:127.0.0.1', ?)")
            .bind(now)
            .execute(&pool)
            .await
            .unwrap();

        let mut before = Vec::new();
        for table in legacy_tables() {
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM \"{table}\""
            )))
            .fetch_one(&pool)
            .await
            .unwrap();
            before.push(count);
        }
        pool.close().await;

        let db = Db::connect(&url).await.unwrap();
        (db, path, before)
    }

    #[tokio::test]
    async fn migration_creates_tutors_and_owner_columns() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-owners-fresh-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());

        // Первый старт создаёт схему, второй обязан быть пустым повтором.
        Db::connect(&url).await.unwrap();
        let db = Db::connect(&url).await.unwrap();

        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(tutors, 0);

        for table in TENANT_TABLES {
            let owner: Vec<(String, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT name, \"notnull\" FROM pragma_table_info('{table}')
                 WHERE name = 'owner_id'"
            )))
            .fetch_all(&db.pool)
            .await
            .unwrap();
            assert_eq!(owner, [("owner_id".to_string(), 0)], "{table}");
            let fk: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('{table}')
                 WHERE \"table\" = 'tutors' AND \"from\" = 'owner_id' AND \"to\" = 'id'"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(fk, 1, "{table}");
        }

        let role: (i64, Option<String>) = sqlx::query_as(
            "SELECT \"notnull\", dflt_value FROM pragma_table_info('users')
             WHERE name = 'role'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(role, (0, None));
        let ambiguous: (i64, Option<String>) = sqlx::query_as(
            "SELECT \"notnull\", dflt_value FROM pragma_table_info('users')
             WHERE name = 'legacy_ambiguous'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(ambiguous, (1, Some("0".to_string())));
        let active: i64 = sqlx::query_scalar(
            "SELECT \"notnull\" FROM pragma_table_info('users') WHERE name = 'active_tutor_id'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(active, 0);
        let active_fk: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM pragma_foreign_key_list('users')
             WHERE \"table\" = 'tutors' AND \"from\" = 'active_tutor_id' AND \"to\" = 'id'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(active_fk, 1);

        for table in ["sessions", "web_logins"] {
            let tutor: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT \"notnull\" FROM pragma_table_info('{table}') WHERE name = 'tutor_id'"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(tutor, 0, "{table}");
            let fk: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM pragma_foreign_key_list('{table}')
                 WHERE \"table\" = 'tutors' AND \"from\" = 'tutor_id' AND \"to\" = 'id'"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(fk, 1, "{table}");
        }

        for index in [
            "tutors_status",
            "students_owner",
            "parents_owner",
            "students_legacy_user",
            "parents_legacy_user",
            "groups_legacy_name",
            "material_drafts_legacy_user",
            "lessons_owner_starts_at",
            "payments_owner",
            "payment_settings_legacy_single",
            "app_settings_legacy_single",
            "digests_sent_legacy_day",
            "releases_sent_legacy_id",
            "invites_owner",
            "tests_owner",
            "materials_owner",
            "homework_owner",
            "test_assignments_owner",
            "student_comments_owner",
        ] {
            let found: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?",
            )
            .bind(index)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(found, 1, "{index}");
        }

        let triggers: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(triggers, 0);
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_preserves_legacy_rows_and_fks() {
        let (db, path, before) = legacy_db("rows").await;

        let mut after = Vec::new();
        for table in legacy_tables() {
            let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM \"{table}\""
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            after.push(count);
        }
        assert_eq!(after, before);
        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(tutors, 0);

        // Старые id на месте, а прежние чтения по-прежнему видят строки.
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM students ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(ids, [10]);
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM lessons ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(ids, [200, 201]);
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM groups ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(ids, [100]);
        let ids: Vec<i64> = db
            .active_students()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, [10]);
        let ids: Vec<i64> = db
            .groups()
            .await
            .unwrap()
            .into_iter()
            .map(|g| g.id)
            .collect();
        assert_eq!(ids, [100]);
        assert_eq!(db.lesson(200).await.unwrap().unwrap().title, "Иван");
        assert_eq!(
            db.app_settings().await.unwrap().unwrap().timezone,
            "Europe/Moscow"
        );
        assert_eq!(
            db.payment_settings().await.unwrap().phone.as_deref(),
            Some("+70000000000")
        );
        // Прежние строки денег и тестов остаются доступны в режиме без кабинетов.
        assert!(db.payment_by_id(700).await.unwrap().is_some());
        assert!(db.receipt_by_id(800).await.unwrap().is_some());
        assert!(db.consumption_by_id(900).await.unwrap().is_some());
        assert!(db.assignment(400).await.unwrap().is_some());
        assert!(db.latest_submission(400).await.unwrap().is_some());
        assert!(db.upload(600).await.unwrap().is_some());
        assert!(db.lesson_warning(200, 10).await.unwrap().is_some());

        // Миграция ничего не записала: все владельцы и роли пусты.
        for table in TENANT_TABLES {
            let owned: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM \"{table}\" WHERE owner_id IS NOT NULL"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(owned, 0, "{table}");
        }
        let identified: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM users
             WHERE role IS NOT NULL OR legacy_ambiguous <> 0 OR active_tutor_id IS NOT NULL",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(identified, 0);
        for table in ["sessions", "web_logins"] {
            let bound: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE tutor_id IS NOT NULL"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(bound, 0, "{table}");
        }

        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");

        // Люди пересобраны; прежние ключи остальных таблиц на месте.
        let normalize = |ddl: &str| ddl.split_whitespace().collect::<Vec<_>>().join(" ");
        for (table, needles) in [
            (
                "students",
                &[
                    "user_id INTEGER NOT NULL REFERENCES users (id)",
                    "UNIQUE (owner_id, user_id)",
                ][..],
            ),
            (
                "parents",
                &[
                    "user_id INTEGER NOT NULL REFERENCES users (id)",
                    "UNIQUE (owner_id, user_id)",
                ][..],
            ),
            (
                "groups",
                &["name TEXT NOT NULL COLLATE NOCASE", "UNIQUE (owner_id, name)"][..],
            ),
            (
                "app_settings",
                &[
                    "id INTEGER PRIMARY KEY NOT NULL",
                    "owner_id INTEGER UNIQUE REFERENCES tutors (id)",
                ][..],
            ),
            (
                "payment_settings",
                &["owner_id INTEGER UNIQUE REFERENCES tutors (id)"][..],
            ),
            ("digests_sent", &["day TEXT NOT NULL", "PRIMARY KEY (owner_id, day)"][..]),
            ("releases_sent", &["id TEXT NOT NULL", "PRIMARY KEY (owner_id, id)"][..]),
        ] {
            let ddl: String = sqlx::query_scalar(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            for needle in needles {
                assert!(normalize(&ddl).contains(needle), "{table}: {needle}: {ddl}");
            }
        }
        // Пересобранная таблица больше не ограничивает число строк одним id.
        let ddl: String = sqlx::query_scalar(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'payment_settings'",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert!(!normalize(&ddl).contains("CHECK (id = 1)"), "{ddl}");
        let rebuilt: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master
             WHERE type = 'table' AND (name GLOB '*_old' OR name GLOB '*_new')",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert!(rebuilt.is_empty(), "{rebuilt:?}");
        let triggers: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(triggers, 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_keeps_legacy_keys_and_upserts() {
        use chrono::{TimeDelta, TimeZone};

        let (db, path, _) = legacy_db("keys").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 10, 0, 0).unwrap();
        let day = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();

        // Старые ключи по-прежнему отвергают дубли: теперь их держат частичные
        // индексы безвладельного режима.
        for sql in [
            "INSERT INTO students (user_id, name) VALUES (2, 'X')",
            "INSERT INTO parents (user_id, name, created_at)
             VALUES (3, 'X', '2026-11-03T10:00:00Z')",
            "INSERT INTO groups (name) VALUES ('group a')",
            "INSERT INTO app_settings (id, timezone, work_start, work_end, step_minutes,
                 lesson_minutes, reminder_minutes, payment_reminder_days, homework_reminder_hours)
             VALUES (2, 'UTC', '09:00', '21:00', 30, 60, '5', '1', '3')",
            "INSERT INTO digests_sent (day) VALUES ('2026-12-01')",
            "INSERT INTO releases_sent (id) VALUES ('2026-10-28')",
        ] {
            assert!(sqlx::query(sql).execute(&db.pool).await.is_err(), "{sql}");
        }

        // Старые пути записи проходят без изменений.
        db.upsert_user(&user(2, None, "Иван")).await.unwrap();
        assert_eq!(db.add_student(2, "Иван", None).await.unwrap().id, 10);
        assert_eq!(db.upsert_group("Group A").await.unwrap().id, 100);
        db.link_child(20, 10).await.unwrap();
        db.link_child(20, 10).await.unwrap();
        let row = db.app_settings().await.unwrap().unwrap();
        db.save_app_settings(&row).await.unwrap();
        db.save_app_settings(&row).await.unwrap();
        assert_eq!(db.ensure_app_settings(&row).await.unwrap(), row);
        db.set_payment_phone(Some("+7")).await.unwrap();
        db.set_payment_phone(None).await.unwrap();
        db.start_draft(2, 200, DraftKind::Materials, now + TimeDelta::hours(1))
            .await
            .unwrap();
        db.start_draft(2, 200, DraftKind::Materials, now + TimeDelta::hours(1))
            .await
            .unwrap();
        assert!(db.mark_digest(day + TimeDelta::days(1)).await.unwrap());
        assert!(!db.mark_digest(day + TimeDelta::days(1)).await.unwrap());
        assert!(db.mark_release("2026-11-01").await.unwrap());
        assert!(!db.mark_release("2026-11-01").await.unwrap());
        db.create_session(1, "hash-2", now, now + TimeDelta::days(1))
            .await
            .unwrap();
        db.create_web_login("wtok-2", 1, now, now + TimeDelta::minutes(10))
            .await
            .unwrap();

        // Новый владелец — настоящая ссылка, а не мёртвая колонка.
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (1, 'Кабинет', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE students SET owner_id = 1 WHERE id = 10")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            sqlx::query("DELETE FROM tutors WHERE id = 1")
                .execute(&db.pool)
                .await
                .is_err()
        );
        assert!(
            sqlx::query("INSERT INTO tutors (id, name, created_at) VALUES (999, 'X', ?)")
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Ключи людей — на кабинет: один пользователь может быть учеником или
    /// родителем двух репетиторов, одинаковое имя группы живёт у каждого своё,
    /// а при отсутствии владельца действуют прежние глобальные ключи. Именно
    /// эти частичные индексы держат старые записи базы без кабинетов.
    #[tokio::test]
    async fn migration_people_keys_are_per_tutor() {
        let (db, path) = test_db("people-keys").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        for id in [10, 11, 20, 21] {
            db.upsert_user(&user(id, None, "Пользователь")).await.unwrap();
        }

        // Ученик: та же пара (user_id, owner_id) повторно не пишется, а другой
        // кабинет получает свою строку.
        for (id, owner) in [(1, 1), (2, 2)] {
            sqlx::query(
                "INSERT INTO students (id, user_id, name, owner_id)
                 VALUES (?, 10, 'Ученик', ?)",
            )
            .bind(id)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        assert!(
            sqlx::query("INSERT INTO students (user_id, name, owner_id) VALUES (10, 'Дубль', 1)")
                .execute(&db.pool)
                .await
                .is_err()
        );
        sqlx::query("INSERT INTO students (user_id, name) VALUES (11, 'Старый')")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            sqlx::query("INSERT INTO students (user_id, name) VALUES (11, 'Дубль')")
                .execute(&db.pool)
                .await
                .is_err()
        );

        // Родитель: то же самое.
        let now = Utc::now().trunc_subsecs(0);
        for (id, owner) in [(1, 1), (2, 2)] {
            sqlx::query(
                "INSERT INTO parents (id, user_id, name, created_at, owner_id)
                 VALUES (?, 20, 'Родитель', ?, ?)",
            )
            .bind(id)
            .bind(now)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        assert!(
            sqlx::query(
                "INSERT INTO parents (user_id, name, created_at, owner_id)
                 VALUES (20, 'Дубль', ?, 1)"
            )
            .bind(now)
            .execute(&db.pool)
            .await
            .is_err()
        );
        sqlx::query("INSERT INTO parents (user_id, name, created_at) VALUES (21, 'Старый', ?)")
            .bind(now)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            sqlx::query("INSERT INTO parents (user_id, name, created_at) VALUES (21, 'Дубль', ?)")
                .bind(now)
                .execute(&db.pool)
                .await
                .is_err()
        );

        // Группа: имя повторяется у двух кабинетов, но не внутри одного и не
        // среди строк без владельца.
        for owner in [1, 2] {
            sqlx::query("INSERT INTO groups (name, owner_id) VALUES ('Python', ?)")
                .bind(owner)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        assert!(
            sqlx::query("INSERT INTO groups (name, owner_id) VALUES ('python', 1)")
                .execute(&db.pool)
                .await
                .is_err()
        );
        sqlx::query("INSERT INTO groups (name) VALUES ('Python')")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            sqlx::query("INSERT INTO groups (name) VALUES ('python')")
                .execute(&db.pool)
                .await
                .is_err()
        );

        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Полный снимок репетиторов: сравнение до/после доказывает идемпотентность.
    async fn tutor_rows(db: &Db) -> Vec<(i64, String, String, String, Option<String>)> {
        sqlx::query_as("SELECT id, name, status, created_at, activated_at FROM tutors ORDER BY id")
            .fetch_all(&db.pool)
            .await
            .unwrap()
    }

    /// Снимок идентичности пользователей: роль, флаг неоднозначности, кабинет.
    async fn identity_rows(db: &Db) -> Vec<(i64, Option<String>, i64, Option<i64>)> {
        sqlx::query_as(
            "SELECT id, role, legacy_ambiguous, active_tutor_id FROM users ORDER BY id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    }

    /// Таблицы подрядчика, где есть строки без владельца.
    async fn null_owner_tables(db: &Db) -> Vec<&'static str> {
        let mut tables = Vec::new();
        for table in TENANT_TABLES {
            let (total, owned): (i64, i64) = sqlx::query_as::<_, (i64, i64)>(
                sqlx::AssertSqlSafe(format!("SELECT COUNT(*), COUNT(owner_id) FROM {table}")),
            )
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if total != owned {
                tables.push(table);
            }
        }
        tables
    }

    /// Таблицы подрядчика, где есть строки с владельцем, отличным от `owner`.
    async fn tables_not_owned_by(db: &Db, owner: i64) -> Vec<&'static str> {
        let mut tables = Vec::new();
        for table in TENANT_TABLES {
            let stray: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE owner_id IS NOT ?"
            )))
            .bind(owner)
            .fetch_one(&db.pool)
            .await
            .unwrap();
            if stray > 0 {
                tables.push(table);
            }
        }
        tables
    }

    #[tokio::test]
    async fn bootstrap_owner_sets_admin_and_keeps_counts() {
        let (db, path, before) = legacy_db("bootstrap").await;

        // Прямая пересборка старой базы: миграция владельца пароля выполнилась
        // до bootstrap, когда кабинетов ещё не было, поэтому привязки нет.
        let pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = -4")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(pin, None);

        db.bootstrap_owner(1).await.unwrap();

        // Один кабинет: id администратора, его имя, сразу активирован.
        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 1);
        assert_eq!(tutors[0].1, "Репетитор");
        assert_eq!(tutors[0].2, "active");
        assert!(!tutors[0].3.is_empty());
        assert!(tutors[0].4.is_some());

        // Прежние строки users не переписаны: те же id, username и имена.
        let users: Vec<(i64, Option<String>, String)> =
            sqlx::query_as("SELECT id, username, name FROM users ORDER BY id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(
            users,
            [
                (-4, Some("web".to_string()), "Веб".to_string()),
                (1, Some("tutor".to_string()), "Репетитор".to_string()),
                (2, Some("student".to_string()), "Иван".to_string()),
                (3, Some("parent".to_string()), "Ольга".to_string()),
            ]
        );

        // Роли: репетитор важнее членств; у ученика и родителя один вид строк.
        assert_eq!(
            identity_rows(&db).await,
            [
                (-4, None, 0, None),
                (1, Some("tutor".to_string()), 0, None),
                (2, Some("student".to_string()), 0, Some(1)),
                (3, Some("parent".to_string()), 0, Some(1)),
            ]
        );

        // Ни одна строка не потеряна и не осталась без владельца.
        for (i, table) in TENANT_TABLES.iter().enumerate() {
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(count, before[i], "{table}");
            let owned: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(owner_id) FROM {table}"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(owned, count, "{table}");
            let stray: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE owner_id IS NOT 1"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(stray, 0, "{table}");
        }

        // Прежние id на месте, старые чтения возвращают те же строки и значения.
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as("SELECT id, owner_id FROM students")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, [(10, Some(1))]);
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as("SELECT id, owner_id FROM parents")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, [(20, Some(1))]);
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as("SELECT id, owner_id FROM groups")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, [(100, Some(1))]);
        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM lessons ORDER BY id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(200, Some(1)), (201, Some(1))]);
        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM student_comments")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(1000, Some(1))]);
        let ids: Vec<i64> = db
            .active_students()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, [10]);
        let ids: Vec<i64> = db
            .groups()
            .await
            .unwrap()
            .into_iter()
            .map(|g| g.id)
            .collect();
        assert_eq!(ids, [100]);
        assert_eq!(db.lesson(200).await.unwrap().unwrap().title, "Иван");

        // Настройки — те же строки и значения, владелец назначен по owner_id.
        let settings: (i64, Option<i64>, String) =
            sqlx::query_as("SELECT id, owner_id, timezone FROM app_settings")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(settings, (1, Some(1), "Europe/Moscow".to_string()));
        let payment: (i64, Option<i64>, Option<String>) =
            sqlx::query_as("SELECT id, owner_id, phone FROM payment_settings")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(payment, (1, Some(1), Some("+70000000000".to_string())));
        assert_eq!(
            db.app_settings().await.unwrap().unwrap().timezone,
            "Europe/Moscow"
        );
        assert_eq!(
            db.payment_settings().await.unwrap().phone.as_deref(),
            Some("+70000000000")
        );
        for table in ["digests_sent", "releases_sent"] {
            let owned: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE owner_id = 1"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(owned, 1, "{table}");
        }

        // Сессии и одноразовые входы не тронуты: кабинет в них выбирает слайс 4.
        let sessions: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT user_id, tutor_id FROM sessions")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(sessions, [(1, None)]);
        // Прежний пароль без владельца и без строк членства достаётся
        // единственному кабинету: другого кабинета в базе нет.
        let pins: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT user_id, tutor_id FROM web_accounts ORDER BY user_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(pins, [(-4, Some(1))]);
        let logins: Vec<(Option<i64>, Option<String>)> =
            sqlx::query_as("SELECT tutor_id, used_at FROM web_logins")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(logins, [(None, None)]);

        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(integrity, "ok");
        let triggers: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(triggers, 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Регистрация второго кабинета после bootstrap: перезапуск с двумя
    /// кабинетами ничего не усыновляет и не переписывает роли.
    #[tokio::test]
    async fn bootstrap_adopts_nothing_after_a_second_tutor_is_registered() {
        let (db, path, before) = legacy_db("bootstrap-register").await;

        db.bootstrap_owner(1).await.unwrap();
        assert_eq!(
            db.register_tutor(5, "Борис", "Кабинет Бориса", &signup_seed("UTC"))
                .await
                .unwrap(),
            Ok(Workspace { tutor: 5, created: true })
        );
        // Перезапуск: кабинетов уже два, поэтому bootstrap обязан не трогать
        // ни одной строки.
        db.bootstrap_owner(1).await.unwrap();

        let tutors = tutor_rows(&db).await;
        assert_eq!(
            tutors.into_iter().map(|t| (t.0, t.2)).collect::<Vec<_>>(),
            [(1, "active".to_string()), (5, "active".to_string())]
        );

        // Второй кабинет не получил ни одной прежней строки: у каждой таблицы
        // владелец 1 остался единственным, строк без владельца нет.
        for (i, table) in TENANT_TABLES.iter().enumerate() {
            let first: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE owner_id = 1"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(first, before[i], "{table}");
            let empty: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE owner_id IS NULL"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(empty, 0, "{table}");
        }

        assert_eq!(
            db.scoped(1).app_settings().await.unwrap().unwrap().timezone,
            "Europe/Moscow"
        );
        assert_eq!(
            db.scoped(5).app_settings().await.unwrap(),
            Some(signup_seed("UTC"))
        );
        assert_eq!(
            identity_rows(&db).await,
            [
                (-4, None, 0, None),
                (1, Some("tutor".to_string()), 0, None),
                (2, Some("student".to_string()), 0, Some(1)),
                (3, Some("parent".to_string()), 0, Some(1)),
                (5, Some("tutor".to_string()), 0, Some(5)),
            ]
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// ADMIN_ID, которого нет среди сохранённых кабинетов, — отказ старта:
    /// иначе бот и веб обслуживали бы чужой id.
    #[tokio::test]
    async fn bootstrap_refuses_a_foreign_admin_id() {
        let (db, path, _) = legacy_db("bootstrap-admin").await;
        db.bootstrap_owner(1).await.unwrap();

        let err = db.bootstrap_owner(5).await.unwrap_err();
        assert!(
            err.to_string().contains("не совпадает с сохранёнными репетиторами"),
            "{err:#}"
        );
        assert_eq!(tutor_rows(&db).await.len(), 1);
        assert!(db.user_by_id(5).await.unwrap().is_none());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Прямой апгрейд: прежние ученик и родитель не становятся репетиторами,
    /// и отказ не пишет ни строки.
    #[tokio::test]
    async fn register_refuses_a_legacy_role_after_upgrade() {
        let (db, path, _) = legacy_db("register-upgrade").await;
        db.bootstrap_owner(1).await.unwrap();

        for (id, name) in [(2, "Иван"), (3, "Ольга")] {
            assert_eq!(
                db.register_tutor(id, "Имя", "Кабинет", &signup_seed("UTC"))
                    .await
                    .unwrap(),
                Err(SignupRefusal::ExistingRole)
            );
            assert_eq!(tutor_rows(&db).await.len(), 1);
            assert_eq!(app_settings_rows(&db).await.len(), 1);
            assert_eq!(db.user_by_id(id).await.unwrap().unwrap().name, name);
        }
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Прямая пересборка базы, где несколько кабинетов появились уже после
    /// миграции паролей: привязка берётся из единственного членства (включая
    /// неактивную строку), а не из ADMIN_ID.
    #[tokio::test]
    async fn bootstrap_adopts_legacy_web_accounts_by_membership_owner() {
        let (db, path, _) = legacy_db("adopt-web").await;
        let now = Utc::now().trunc_subsecs(0);

        // Сразу после миграций, до bootstrap: привязок нет.
        let pins: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT user_id, tutor_id FROM web_accounts ORDER BY user_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(pins, [(-4, None)]);

        // Второй кабинет и `owner_id` у прежних строк: без этого bootstrap с
        // несколькими кабинетами откажется угадывать владельца.
        sqlx::query("INSERT INTO users (id, username, name) VALUES (9, NULL, 'Второй')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (1, 'Первый', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (9, 'Второй', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        for table in TENANT_TABLES {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "UPDATE {table} SET owner_id = 1"
            )))
            .execute(&db.pool)
            .await
            .unwrap();
        }

        // Web-аккаунт -4 состоит (неактивным учеником) во втором кабинете, а
        // -5 — неактивным родителем в первом. Оба должны получить свой кабинет.
        sqlx::query(
            "INSERT INTO students (user_id, name, active, owner_id)
             VALUES (-4, 'Веб', 0, 9)",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO users (id, username, name) VALUES (-5, NULL, 'Родитель')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES (-5, 'Родитель', 0, ?, 1)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (-5, '79990000005', 'hash', ?)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();

        // -6 состоит в обоих кабинетах: владельца не угадываем, привязка
        // остаётся NULL и вход по паролю закрыт.
        sqlx::query("INSERT INTO users (id, username, name) VALUES (-6, NULL, 'Общий')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO students (user_id, name, active, owner_id)
             VALUES (-6, 'Общий', 1, 1)",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES (-6, 'Общий', 1, ?, 9)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at)
             VALUES (-6, '79990000006', 'hash', ?)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();

        db.bootstrap_owner(1).await.unwrap();

        let pins: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT user_id, tutor_id FROM web_accounts ORDER BY user_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(pins, [(-6, None), (-5, Some(1)), (-4, Some(9))]);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Прямая пересборка: у web-аккаунта с членством в двух кабинетах нельзя
    /// восстановить, какой кабинет выдал прежнюю сессию, поэтому отзываются все
    /// его сессии — и без кабинета, и уже привязанные к кабинету A или B.
    /// Сессия аккаунта с одним кабинетом и сессия не-web аккаунта остаются:
    /// миграция трогает только общие web-аккаунты.
    #[tokio::test]
    async fn upgrade_revokes_shared_web_sessions() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-migration-shared-sessions-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::migrate!("./migrations")
            .run_to(20261210000008, &pool)
            .await
            .unwrap();
        let now = "2026-12-01T00:00:00Z";
        let expires = "2027-01-01T00:00:00Z";
        for sql in [
            "INSERT INTO users (id, username, name) VALUES (1, NULL, 'Первый')",
            "INSERT INTO users (id, username, name) VALUES (2, NULL, 'Второй')",
            "INSERT INTO users (id, username, name) VALUES (10, NULL, 'Общий')",
            "INSERT INTO users (id, username, name) VALUES (11, NULL, 'Один')",
            "INSERT INTO users (id, username, name) VALUES (12, NULL, 'Telegram')",
            "INSERT INTO tutors (id, name, created_at) VALUES (1, 'Первый', '2026-12-01T00:00:00Z')",
            "INSERT INTO tutors (id, name, created_at) VALUES (2, 'Второй', '2026-12-01T00:00:00Z')",
            "INSERT INTO students (user_id, name, active, owner_id) VALUES (10, 'Общий', 1, 1)",
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES (10, 'Общий', 0, '2026-12-01T00:00:00Z', 2)",
            "INSERT INTO students (user_id, name, active, owner_id) VALUES (11, 'Один', 1, 1)",
            "INSERT INTO students (user_id, name, active, owner_id) VALUES (12, 'Telegram', 1, 1)",
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES (12, 'Telegram', 1, '2026-12-01T00:00:00Z', 2)",
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at, tutor_id)
             VALUES (10, '79990000010', 'hash', '2026-12-01T00:00:00Z', 1)",
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at, tutor_id)
             VALUES (11, '79990000011', 'hash', '2026-12-01T00:00:00Z', 1)",
        ] {
            sqlx::query(sql).execute(&pool).await.unwrap();
        }
        for (user_id, token, tutor) in [
            (10, "shared-a", Some(1)),
            (10, "shared-b", Some(2)),
            (10, "shared-null", None),
            (11, "single-bound", Some(1)),
            (11, "single-null", None),
            (12, "tg-a", Some(1)),
            (12, "tg-b", Some(2)),
            (1, "tutor", Some(1)),
        ] {
            sqlx::query(
                "INSERT INTO sessions (token_hash, user_id, tutor_id, created_at, expires_at)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(token)
            .bind(user_id)
            .bind(tutor)
            .bind(now)
            .bind(expires)
            .execute(&pool)
            .await
            .unwrap();
        }

        sqlx::migrate!("./migrations").run(&pool).await.unwrap();

        let tokens: Vec<String> =
            sqlx::query_scalar("SELECT token_hash FROM sessions ORDER BY token_hash")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            tokens,
            ["single-bound", "single-null", "tg-a", "tg-b", "tutor"]
        );
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert!(fk.is_empty(), "PRAGMA foreign_key_check: {fk:?}");
        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    /// Отзыв общих сессий — разовый шаг миграции. Новая законная сессия общего
    /// web-аккаунта в кабинете A переживает перезапуск: bootstrap её не трогает.
    #[tokio::test]
    async fn shared_web_session_survives_restart() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-shared-session-restart-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let db = Db::connect(&url).await.unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_parent_row(&db, 10, Some(2), true).await;
        sqlx::query(
            "INSERT INTO web_accounts (user_id, login, password_hash, created_at, tutor_id)
             VALUES (10, '79990000010', 'hash', '2026-12-01T00:00:00Z', 1)",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let issued = db
            .scoped(1)
            .create_tutor_session(10, "new-login", now, now + TimeDelta::days(30))
            .await
            .unwrap();
        assert!(issued);
        drop(db);

        let db = Db::connect(&url).await.unwrap();
        db.bootstrap_owner(1).await.unwrap();
        let tokens: Vec<String> =
            sqlx::query_scalar("SELECT token_hash FROM sessions ORDER BY token_hash")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(tokens, ["new-login"]);
        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_idempotent() {
        let (db, path) = test_db("bootstrap-fresh").await;

        db.bootstrap_owner(7).await.unwrap();
        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 7);
        assert_eq!(tutors[0].1, "Мой кабинет");
        assert_eq!(tutors[0].2, "active");
        assert!(!tutors[0].3.is_empty());
        assert!(tutors[0].4.is_some());
        let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = 7")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(name, "Мой кабинет");
        assert_eq!(
            identity_rows(&db).await,
            [(7, Some("tutor".to_string()), 0, None)]
        );
        for table in TENANT_TABLES {
            let count: i64 =
                sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(count, 0, "{table}");
        }

        // Настоящий порядок старта: ensure_app_settings на безвладельном
        // дескрипторе сразу пишет строку единственного активного кабинета.
        let seed = AppSettings {
            digest_time: Some("21:00".to_string()),
            timezone: "Europe/Moscow".to_string(),
            work_start: "09:00".to_string(),
            work_end: "21:00".to_string(),
            step_minutes: 60,
            lesson_minutes: 60,
            reminder_minutes: "5,30,1440".to_string(),
            payment_reminder_days: "1,3".to_string(),
            homework_reminder_hours: "3,24".to_string(),
        };
        db.ensure_app_settings(&seed).await.unwrap();
        let settings: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM app_settings")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(settings, [(1, Some(7))]);

        // Второй bootstrap — пустой повтор, а не присвоение этой строки.
        let tutors_before = tutor_rows(&db).await;
        let identity_before = identity_rows(&db).await;
        db.bootstrap_owner(7).await.unwrap();
        assert_eq!(tutor_rows(&db).await, tutors_before);
        assert_eq!(identity_rows(&db).await, identity_before);
        let settings: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM app_settings")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(settings, [(1, Some(7))]);
        assert!(tables_not_owned_by(&db, 7).await.is_empty());

        // Третий старт не меняет ничего.
        let tutors_after = tutor_rows(&db).await;
        let identity_after = identity_rows(&db).await;
        db.bootstrap_owner(7).await.unwrap();
        assert_eq!(tutor_rows(&db).await, tutors_after);
        assert_eq!(identity_rows(&db).await, identity_after);
        assert!(tables_not_owned_by(&db, 7).await.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tenant_without_owner_fails() {
        let (db, path) = test_db("tenant").await;

        // Дескриптор из `connect` — общий: tenant() отказывает, а не подставляет id.
        assert_eq!(
            db.tenant().unwrap_err().to_string(),
            "запрос без репетитора: нет контекста"
        );
        assert_eq!(db.scoped(1).tenant().unwrap(), 1);
        // Клон сохраняет владельца.
        assert_eq!(db.scoped(1).clone().tenant().unwrap(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scoped_handle_shares_pool_and_keeps_owner() {
        let (db, path) = test_db("scoped-pool").await;

        // Запись общим дескриптором видна дескриптору кабинета.
        db.upsert_user(&user(5, Some("u"), "Ученик"))
            .await
            .unwrap();
        assert_eq!(
            db.scoped(1).user_by_id(5).await.unwrap().unwrap().name,
            "Ученик"
        );

        // И наоборот: один пул, один файл.
        db.scoped(1)
            .upsert_user(&user(6, None, "Второй"))
            .await
            .unwrap();
        assert_eq!(
            db.user_by_id(6).await.unwrap().unwrap().name,
            "Второй"
        );
        assert_eq!(db.scoped(1).tenant().unwrap(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn identity_query_on_scoped_handle_ignores_owner() {
        // `test_db` не создаёт ни одного репетитора: кабинета 9 в базе нет.
        let (db, path) = test_db("scoped-identity").await;

        db.scoped(9)
            .upsert_user(&user(7, None, "Без кабинета"))
            .await
            .unwrap();
        assert_eq!(
            db.user_by_id(7).await.unwrap().unwrap().name,
            "Без кабинета"
        );
        assert!(
            db.scoped(9)
                .users()
                .await
                .unwrap()
                .iter()
                .any(|u| u.id == 7)
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_readopts_transitional_rows() {
        let (db, path, _) = legacy_db("transition").await;
        db.bootstrap_owner(1).await.unwrap();

        // Запись людей уже знает кабинет: единственный активный репетитор
        // получает строку сразу. Черновик и отметка дайджеста следуют за тем
        // же разрешённым кабинетом.
        db.upsert_user(&user(4, None, "Пётр")).await.unwrap();
        let late = db.add_student(4, "Пётр", None).await.unwrap();
        assert_eq!(late.id, 11);
        db.start_draft(
            4,
            200,
            DraftKind::Materials,
            Utc::now() + TimeDelta::hours(1),
        )
        .await
        .unwrap();
        db.mark_digest(NaiveDate::from_ymd_opt(2026, 12, 2).unwrap())
            .await
            .unwrap();

        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
            .bind(late.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM material_drafts WHERE user_id = 4")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM digests_sent WHERE day = '2026-12-02'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));

        // Другой ADMIN_ID отвергается до обслуживания: чужой кабинет не начинается,
        // владельцы и роли не меняются.
        let err = db.bootstrap_owner(3).await.unwrap_err().to_string();
        assert!(err.contains("ADMIN_ID=3"), "{err}");
        assert!(err.contains("[1]"), "{err}");
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
            .bind(late.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));
        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 1);
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(users, 5);
        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 4")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        // Роль ученика записал путь создания, а не откатившийся старт.
        assert_eq!(role.as_deref(), Some("student"));

        // Повторный старт с настоящим ADMIN_ID забирает поздние строки.
        db.bootstrap_owner(1).await.unwrap();
        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 1);
        assert_eq!(tutors[0].1, "Репетитор");
        assert_eq!(tutors[0].2, "active");
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(users, 5);
        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 3")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(role.as_deref(), Some("parent"));
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
            .bind(late.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM material_drafts WHERE user_id = 4")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM digests_sent WHERE day = '2026-12-02'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));
        let row: (Option<String>, Option<i64>) =
            sqlx::query_as("SELECT role, active_tutor_id FROM users WHERE id = 4")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(row, (Some("student".to_string()), Some(1)));
        assert!(tables_not_owned_by(&db, 1).await.is_empty());
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_keeps_admin_on_role_overlap() {
        let (db, path, _) = legacy_db("overlap").await;
        let now = Utc::now().trunc_subsecs(0);

        // Администратор уже ученик и родитель — допустимое прежнее пересечение;
        // у нового пользователя тоже обе строки.
        sqlx::query("INSERT INTO users (id, username, name) VALUES (5, 'both', 'Оба')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO students (id, user_id, name) VALUES (11, 1, 'Репетитор')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO parents (id, user_id, name, created_at) VALUES (21, 1, 'Репетитор', ?)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO students (id, user_id, name) VALUES (12, 5, 'Оба')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO parents (id, user_id, name, created_at) VALUES (22, 5, 'Оба', ?)")
            .bind(now)
            .execute(&db.pool)
            .await
            .unwrap();

        // Старт не падает на допустимом пересечении: роль репетитора важнее.
        db.bootstrap_owner(1).await.unwrap();
        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 1);
        assert_eq!(
            identity_rows(&db).await,
            [
                (-4, None, 0, None),
                // У репетитора есть активная строка ученика, её владелец — он сам.
                (1, Some("tutor".to_string()), 0, Some(1)),
                (2, Some("student".to_string()), 0, Some(1)),
                (3, Some("parent".to_string()), 0, Some(1)),
                (5, None, 1, Some(1)),
            ]
        );
        assert!(db.student_by_user_id(1).await.unwrap().is_some());
        assert!(db.parent_by_user_id(1).await.unwrap().is_some());
        let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(users, 5);
        assert!(null_owner_tables(&db).await.is_empty());
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());
        let triggers: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM sqlite_master WHERE type = 'trigger'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(triggers, 0);

        // Поддержка уже выбрала роль неоднозначному пользователю: повторный
        // старт сохраняет роль и только подтверждает старый флаг.
        sqlx::query("UPDATE users SET role = 'student' WHERE id = 5")
            .execute(&db.pool)
            .await
            .unwrap();
        db.bootstrap_owner(1).await.unwrap();
        let row: (Option<String>, i64, Option<i64>) = sqlx::query_as(
            "SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = 5",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(row, (Some("student".to_string()), 1, Some(1)));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_clears_inferred_role_when_overlap_detected() {
        let (db, path, _) = legacy_db("late-overlap").await;

        // Первый старт вывел роль из единственной строки ученика.
        db.bootstrap_owner(1).await.unwrap();
        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 2")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(role.as_deref(), Some("student"));

        // Позже у того же пользователя появилась строка родителя: student —
        // вывод прошлого старта, а не выбор поддержки, поэтому роль снимается.
        sqlx::query(
            "INSERT INTO parents (id, user_id, name, created_at) VALUES (21, 2, 'Иван', ?)",
        )
        .bind(Utc::now().trunc_subsecs(0))
        .execute(&db.pool)
        .await
        .unwrap();
        db.bootstrap_owner(1).await.unwrap();
        let row: (Option<String>, i64, Option<i64>) =
            sqlx::query_as("SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = 2")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(row, (None, 1, Some(1)));
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM parents WHERE id = 21")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_keeps_ambiguity_when_one_membership_removed() {
        let (db, path, _) = legacy_db("removed-overlap").await;
        let now = Utc::now().trunc_subsecs(0);

        sqlx::query("INSERT INTO users (id, username, name) VALUES (5, 'both', 'Оба')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO students (id, user_id, name) VALUES (11, 5, 'Оба')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO parents (id, user_id, name, created_at) VALUES (21, 5, 'Оба', ?)")
            .bind(now)
            .execute(&db.pool)
            .await
            .unwrap();

        // Первый старт помечает пользователя с обеими строками.
        db.bootstrap_owner(1).await.unwrap();
        let row: (Option<String>, i64, Option<i64>) =
            sqlx::query_as("SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = 5")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(row, (None, 1, Some(1)));

        // Вторая строка исчезла: вывод роли из одной оставшейся строки не должен
        // ни снять флаг, ни назначить роль без поддержки.
        sqlx::query("DELETE FROM parents WHERE user_id = 5")
            .execute(&db.pool)
            .await
            .unwrap();
        db.bootstrap_owner(1).await.unwrap();
        let row: (Option<String>, i64, Option<i64>) =
            sqlx::query_as("SELECT role, legacy_ambiguous, active_tutor_id FROM users WHERE id = 5")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(row, (None, 1, Some(1)));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_refuses_ambiguous_owner() {
        let (db, path, _) = legacy_db("multi").await;
        db.bootstrap_owner(1).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        sqlx::query("INSERT INTO users (id, username, name) VALUES (9, 'second', 'Второй')")
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (9, 'Второй', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        db.upsert_user(&user(10, None, "Новый")).await.unwrap();
        // Прежний писатель оставлял строку без владельца; путь создания так уже
        // не пишет (два кабинета — отказ), поэтому строка пишется напрямую.
        let late: i64 = sqlx::query_scalar(
            "INSERT INTO students (user_id, name) VALUES (10, 'Новый') RETURNING id",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();

        // Два кабинета и строка без владельца: угадывать нельзя, старт падает.
        let err = db.bootstrap_owner(1).await.unwrap_err().to_string();
        assert!(err.contains("несколько"), "{err}");
        assert!(err.contains("students"), "{err}");

        // Владельца нет: bootstrap откатился.
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
            .bind(late)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, None);
        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(tutors, 2);

        // Разрешение вручную: строка получает владельца, повторный старт проходит.
        sqlx::query("UPDATE students SET owner_id = 9 WHERE id = ?")
            .bind(late)
            .execute(&db.pool)
            .await
            .unwrap();
        db.bootstrap_owner(1).await.unwrap();
        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(tutors, 2);
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
            .bind(late)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(9));
        let row: (Option<String>, Option<i64>) =
            sqlx::query_as("SELECT role, active_tutor_id FROM users WHERE id = 10")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(row, (Some("student".to_string()), Some(9)));
        assert!(null_owner_tables(&db).await.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_rolls_back_adopted_rows_on_failure() {
        let (db, path, _) = legacy_db("rollback").await;

        // Сбой после того, как часть таблиц уже усыновлена: последняя таблица
        // отказывает в UPDATE, поэтому весь BEGIN IMMEDIATE обязан откатиться.
        sqlx::query(
            "CREATE TRIGGER bootstrap_fail_adoption BEFORE UPDATE ON releases_sent
             BEGIN SELECT RAISE(ABORT, 'bootstrap rollback probe'); END",
        )
        .execute(&db.pool)
        .await
        .unwrap();

        let err = db.bootstrap_owner(1).await.unwrap_err().to_string();
        assert!(err.contains("bootstrap rollback probe"), "{err}");

        // Ни кабинет, ни роли, ни владельцы не остались от откатившейся попытки.
        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(tutors, 0);
        for table in TENANT_TABLES {
            let owned: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(owner_id) FROM {table}"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            assert_eq!(owned, 0, "{table}");
        }
        // Пересобранная строка реквизитов тоже не усыновлена: транзакция откатилась
        // целиком, хотя payment_settings обрабатывается раньше releases_sent.
        let payment: (Option<i64>, Option<String>) =
            sqlx::query_as("SELECT owner_id, phone FROM payment_settings")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(payment, (None, Some("+70000000000".to_string())));
        let payment_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM payment_settings")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(payment_rows, 1);
        assert_eq!(
            identity_rows(&db).await,
            [
                (-4, None, 0, None),
                (1, None, 0, None),
                (2, None, 0, None),
                (3, None, 0, None),
            ]
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn bootstrap_owner_rolls_back_when_foreign_key_check_fails() {
        let (db, path, _) = legacy_db("fk-rollback").await;

        // Повреждённые данные могли получить висячую ссылку в обход проверки:
        // вставляем её с выключенным внешним ключом, как это сделал бы такой писатель.
        let mut conn = db.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("UPDATE lessons SET owner_id = 999 WHERE id = 200")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        // Усыновление и роли проходят, но финальная проверка находит висячую
        // ссылку и отменяет всю транзакцию.
        let err = db.bootstrap_owner(1).await.unwrap_err().to_string();
        assert!(err.contains("PRAGMA foreign_key_check"), "{err}");

        // Откат: кабинет и роли не созданы, усыновление отменено, а исходная
        // висячая ссылка осталась нетронутой.
        let tutors: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM tutors")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(tutors, 0);
        for table in TENANT_TABLES {
            let owned: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(owner_id) FROM {table}"
            )))
            .fetch_one(&db.pool)
            .await
            .unwrap();
            let expected = i64::from(table == "lessons");
            assert_eq!(owned, expected, "{table}");
        }
        let invalid: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM lessons WHERE id = 200")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(invalid, Some(999));
        assert_eq!(
            identity_rows(&db).await,
            [
                (-4, None, 0, None),
                (1, None, 0, None),
                (2, None, 0, None),
                (3, None, 0, None),
            ]
        );
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert_eq!(fk.len(), 1);
        assert_eq!(fk[0].get::<String, _>("table"), "lessons");

        // Ремонт ссылки и повторный старт: всё усыновляется и роли записаны.
        sqlx::query("UPDATE lessons SET owner_id = NULL WHERE id = 200")
            .execute(&db.pool)
            .await
            .unwrap();
        db.bootstrap_owner(1).await.unwrap();
        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 1);
        assert!(tables_not_owned_by(&db, 1).await.is_empty());
        assert_eq!(
            identity_rows(&db).await,
            [
                (-4, None, 0, None),
                (1, Some("tutor".to_string()), 0, None),
                (2, Some("student".to_string()), 0, Some(1)),
                (3, Some("parent".to_string()), 0, Some(1)),
            ]
        );
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn bootstrap_owner_concurrent_starts_are_serialized() {
        let (db, path, _) = legacy_db("concurrent").await;

        // Два старта на одном кабинете: BEGIN IMMEDIATE сериализует их, второй
        // видит готового репетитора и не создаёт второго.
        let (first, second) = tokio::join!(db.bootstrap_owner(1), db.bootstrap_owner(1));
        first.unwrap();
        second.unwrap();

        let tutors = tutor_rows(&db).await;
        assert_eq!(tutors.len(), 1);
        assert_eq!(tutors[0].0, 1);
        assert!(null_owner_tables(&db).await.is_empty());
        assert!(tables_not_owned_by(&db, 1).await.is_empty());
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Кабинет с собственной строкой пользователя.
    async fn seed_tutor(db: &Db, id: i64, name: &str, status: &str) {
        db.upsert_user(&user(id, None, name)).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(name)
        .bind(status)
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    async fn seed_student_row(db: &Db, user_id: i64, owner: Option<i64>, active: bool) {
        db.upsert_user(&user(user_id, None, "Ученик")).await.unwrap();
        sqlx::query(
            "INSERT INTO students (user_id, name, active, owner_id) VALUES (?, 'Ученик', ?, ?)",
        )
        .bind(user_id)
        .bind(active)
        .bind(owner)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    async fn seed_parent_row(db: &Db, user_id: i64, owner: Option<i64>, active: bool) {
        db.upsert_user(&user(user_id, None, "Родитель")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        sqlx::query(
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES (?, 'Родитель', ?, ?, ?)",
        )
        .bind(user_id)
        .bind(active)
        .bind(now)
        .bind(owner)
        .execute(&db.pool)
        .await
        .unwrap();
    }

    /// Проверка внешних ключей после записи: тест не должен оставлять битые ссылки.
    async fn assert_no_fk_violations(db: &Db) {
        let fk = sqlx::query("PRAGMA foreign_key_check")
            .fetch_all(&db.pool)
            .await
            .unwrap();
        assert!(fk.is_empty(), "PRAGMA foreign_key_check: {fk:?}");
    }

    #[tokio::test]
    async fn ensure_role_allows_same_role() {
        let (db, path) = test_db("role-same").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();

        let mut conn = db.pool.acquire().await.unwrap();
        assert_eq!(ensure_role(&mut conn, 10, AccountRole::Student).await.unwrap(), Ok(()));
        assert_eq!(ensure_role(&mut conn, 10, AccountRole::Student).await.unwrap(), Ok(()));
        drop(conn);

        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(role.as_deref(), Some("student"));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn ensure_role_blocks_student_then_parent() {
        let (db, path) = test_db("role-second").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();

        let mut conn = db.pool.acquire().await.unwrap();
        assert_eq!(ensure_role(&mut conn, 10, AccountRole::Student).await.unwrap(), Ok(()));
        assert_eq!(
            ensure_role(&mut conn, 10, AccountRole::Parent).await.unwrap(),
            Err(RoleConflict::Existing(AccountRole::Student))
        );
        drop(conn);

        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(role.as_deref(), Some("student"));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn ensure_role_blocks_ambiguous() {
        let (db, path) = test_db("role-ambiguous").await;
        db.upsert_user(&user(10, None, "Оба")).await.unwrap();
        sqlx::query("UPDATE users SET legacy_ambiguous = 1 WHERE id = 10")
            .execute(&db.pool)
            .await
            .unwrap();

        let mut conn = db.pool.acquire().await.unwrap();
        assert_eq!(
            ensure_role(&mut conn, 10, AccountRole::Student).await.unwrap(),
            Err(RoleConflict::LegacyAmbiguous)
        );
        drop(conn);

        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(role, None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Настройки нового кабинета: все обязательные колонки заполнены.
    fn signup_seed(zone: &str) -> AppSettings {
        AppSettings {
            digest_time: Some("21:00".to_string()),
            timezone: zone.to_string(),
            work_start: "09:00".to_string(),
            work_end: "21:00".to_string(),
            step_minutes: 60,
            lesson_minutes: 60,
            reminder_minutes: "5,30,1440".to_string(),
            payment_reminder_days: "1,3".to_string(),
            homework_reminder_hours: "3,24".to_string(),
        }
    }

    /// Строка настроек целиком: владелец плюс девять колонок `AppSettings`.
    type AppSettingsRow = (
        Option<i64>,
        Option<String>,
        String,
        String,
        String,
        i64,
        i64,
        String,
        String,
        String,
    );

    async fn app_settings_rows(db: &Db) -> Vec<AppSettingsRow> {
        sqlx::query_as(
            "SELECT owner_id, digest_time, timezone, work_start, work_end, step_minutes,
                    lesson_minutes, reminder_minutes, payment_reminder_days,
                    homework_reminder_hours
             FROM app_settings ORDER BY owner_id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    }

    /// Строка реквизитов целиком: владелец плюс пять колонок `PaymentSettings`.
    type PaymentSettingsRow = (
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<i64>,
    );

    async fn payment_settings_rows(db: &Db) -> Vec<PaymentSettingsRow> {
        sqlx::query_as(
            "SELECT owner_id, phone, qr_path, qr_filename, qr_mime, qr_size
             FROM payment_settings ORDER BY owner_id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn register_creates_tutor_and_settings() {
        let (db, path) = test_db("register-create").await;
        let seed = signup_seed("Europe/Moscow");

        assert_eq!(
            db.register_tutor(42, "Иван", "Кабинет Ивана", &seed).await.unwrap(),
            Ok(Workspace { tutor: 42, created: true })
        );

        let user = db.user_by_id(42).await.unwrap().unwrap();
        assert_eq!(user.name, "Иван");
        assert_eq!(user.username, None);
        let role = db.user_role(42).await.unwrap().unwrap();
        assert_eq!(role.role, Some(AccountRole::Tutor));
        assert!(!role.legacy_ambiguous);
        assert_eq!(role.active_tutor_id, Some(42));
        let tutor = db.tutor_row(42).await.unwrap().unwrap();
        assert_eq!(tutor.name, "Кабинет Ивана");
        assert_eq!(tutor.status, TutorStatus::Active);
        assert!(tutor.activated_at.is_some());
        assert_eq!(db.scoped(42).app_settings().await.unwrap(), Some(seed));
        assert_eq!(
            db.scoped(42).payment_settings().await.unwrap(),
            PaymentSettings::default()
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM app_settings WHERE owner_id = 42"
            )
            .fetch_one(&db.pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM payment_settings WHERE owner_id = 42"
            )
            .fetch_one(&db.pool)
            .await
            .unwrap(),
            1
        );
        assert_eq!(db.login_by_user_id(42).await.unwrap(), None);
        assert!(!db.can_register(42).await.unwrap());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn register_retry_is_idempotent() {
        let (db, path) = test_db("register-retry").await;
        db.register_tutor(42, "Иван", "Кабинет Ивана", &signup_seed("Europe/Moscow"))
            .await
            .unwrap()
            .unwrap();

        let tutors = tutor_rows(&db).await;
        let identity = identity_rows(&db).await;
        let user: (i64, Option<String>, String) =
            sqlx::query_as("SELECT id, username, name FROM users WHERE id = 42")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        let settings = app_settings_rows(&db).await;
        let payments = payment_settings_rows(&db).await;

        assert_eq!(
            db.register_tutor(
                42,
                "Другое имя",
                "Другой кабинет",
                &signup_seed("Asia/Vladivostok")
            )
            .await
            .unwrap(),
            Ok(Workspace { tutor: 42, created: false })
        );

        assert_eq!(tutor_rows(&db).await, tutors);
        assert_eq!(identity_rows(&db).await, identity);
        assert_eq!(
            sqlx::query_as::<_, (i64, Option<String>, String)>(
                "SELECT id, username, name FROM users WHERE id = 42"
            )
            .fetch_one(&db.pool)
            .await
            .unwrap(),
            user
        );
        assert_eq!(app_settings_rows(&db).await, settings);
        assert_eq!(payment_settings_rows(&db).await, payments);
        assert_eq!(settings.len(), 1);
        assert_eq!(payments.len(), 1);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn register_blocks_existing_role() {
        let (db, path) = test_db("register-role").await;
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        db.exec_test_sql("UPDATE users SET role = 'student' WHERE id = 42")
            .await
            .unwrap();

        assert_eq!(
            db.register_tutor(42, "Иван", "Кабинет Ивана", &signup_seed("Europe/Moscow"))
                .await
                .unwrap(),
            Err(SignupRefusal::ExistingRole)
        );
        assert!(db.tutor_row(42).await.unwrap().is_none());
        assert!(app_settings_rows(&db).await.is_empty());
        assert_eq!(
            db.user_role(42).await.unwrap().unwrap().role,
            Some(AccountRole::Student)
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn register_blocks_flagged_legacy_user() {
        let (db, path) = test_db("register-legacy").await;
        db.upsert_user(&user(42, None, "Оба")).await.unwrap();
        db.exec_test_sql("UPDATE users SET legacy_ambiguous = 1 WHERE id = 42")
            .await
            .unwrap();

        assert_eq!(
            db.register_tutor(42, "Оба", "Кабинет", &signup_seed("Europe/Moscow"))
                .await
                .unwrap(),
            Err(SignupRefusal::LegacyAmbiguous)
        );
        assert!(db.tutor_row(42).await.unwrap().is_none());
        assert!(app_settings_rows(&db).await.is_empty());
        assert!(payment_settings_rows(&db).await.is_empty());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn register_blocks_membership_without_role() {
        let (db, path) = test_db("register-membership").await;
        seed_tutor(&db, 1, "Репетитор", "active").await;
        seed_student_row(&db, 42, Some(1), true).await;
        assert_eq!(db.user_role(42).await.unwrap().unwrap().role, None);

        assert_eq!(
            db.register_tutor(42, "Ученик", "Кабинет", &signup_seed("Europe/Moscow"))
                .await
                .unwrap(),
            Err(SignupRefusal::Membership)
        );
        assert!(db.tutor_row(42).await.unwrap().is_none());
        assert!(app_settings_rows(&db).await.is_empty());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn register_refuses_suspended_tutor() {
        let (db, path) = test_db("register-suspended").await;
        db.register_tutor(42, "Иван", "Кабинет Ивана", &signup_seed("Europe/Moscow"))
            .await
            .unwrap()
            .unwrap();
        db.exec_test_sql("UPDATE tutors SET status = 'suspended' WHERE id = 42")
            .await
            .unwrap();
        let tutors = tutor_rows(&db).await;
        let settings = app_settings_rows(&db).await;

        assert_eq!(
            db.register_tutor(42, "Иван", "Другой", &signup_seed("Asia/Vladivostok"))
                .await
                .unwrap(),
            Err(SignupRefusal::Suspended)
        );
        assert_eq!(tutor_rows(&db).await, tutors);
        assert_eq!(app_settings_rows(&db).await, settings);
        assert_eq!(settings.len(), 1);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn signup_draft_round_trip() {
        let (db, path) = test_db("signup-draft-round-trip").await;
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);
        let revision = "000000000000002a";

        assert!(matches!(
            db.start_signup_draft(42, Some("Иван"), 7, revision, expires)
                .await
                .unwrap(),
            SignupStart::Started(_)
        ));
        assert_eq!(
            db.signup_draft(42, now).await.unwrap(),
            Some(SignupDraft {
                name: Some("Иван".to_string()),
                timezone: None,
                stage: SignupStage::Name,
                prompt_message_id: Some(7),
                revision: Some(revision.to_string()),
            })
        );

        assert!(
            db.set_signup_name(42, revision, "Иван Петров", now, expires)
                .await
                .unwrap()
        );
        assert_eq!(
            db.signup_draft(42, now).await.unwrap(),
            Some(SignupDraft {
                name: Some("Иван Петров".to_string()),
                timezone: None,
                stage: SignupStage::Timezone,
                prompt_message_id: Some(7),
                revision: Some(revision.to_string()),
            })
        );
        // Шаг уже другой: старое нажатие имени ничего не меняет.
        assert!(
            !db.set_signup_name(42, revision, "Другое имя", now, expires)
                .await
                .unwrap()
        );
        // Другая ревизия не двигает эту попытку.
        assert!(
            !db.set_signup_name(42, "000000000000002b", "Другое имя", now, expires)
                .await
                .unwrap()
        );

        assert!(
            db.set_signup_timezone(42, revision, "Asia/Vladivostok", now, expires)
                .await
                .unwrap()
        );
        assert_eq!(
            db.signup_draft(42, now).await.unwrap(),
            Some(SignupDraft {
                name: Some("Иван Петров".to_string()),
                timezone: Some("Asia/Vladivostok".to_string()),
                stage: SignupStage::Confirm,
                prompt_message_id: Some(7),
                revision: Some(revision.to_string()),
            })
        );

        // Новый экран — новые живые кнопки этой же ревизии и шага.
        assert!(
            db.set_signup_prompt(42, revision, SignupStage::Confirm, 8, now)
                .await
                .unwrap()
        );
        assert_eq!(
            db.signup_draft(42, now).await.unwrap().unwrap().prompt_message_id,
            Some(8)
        );
        // Запоздавшая привязка не переезжает на чужую ревизию или шаг.
        assert!(
            !db.set_signup_prompt(42, "000000000000002b", SignupStage::Confirm, 9, now)
                .await
                .unwrap()
        );
        assert!(
            !db.set_signup_prompt(42, revision, SignupStage::Timezone, 9, now)
                .await
                .unwrap()
        );

        assert!(db.end_signup_draft(42, revision).await.unwrap());
        assert!(!db.end_signup_draft(42, revision).await.unwrap());
        assert_eq!(db.signup_draft(42, now).await.unwrap(), None);
        assert!(
            !db.set_signup_prompt(42, revision, SignupStage::Confirm, 9, now)
                .await
                .unwrap()
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Живой черновик не перетирается повторным началом; после отмены новая
    /// попытка получает новую ревизию.
    #[tokio::test]
    async fn live_signup_draft_is_not_restarted() {
        let (db, path) = test_db("signup-draft-live").await;
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);

        assert!(matches!(
            db.start_signup_draft(
                42,
                Some("Иван"),
                7,
                "0000000000000001",
                expires
            )
            .await
            .unwrap(),
            SignupStart::Started(_)
        ));
        assert!(matches!(
            db.start_signup_draft(
                42,
                Some("Другое"),
                8,
                "0000000000000002",
                expires
            )
            .await
            .unwrap(),
            SignupStart::Live(_)
        ));
        assert_eq!(
            db.signup_draft(42, now).await.unwrap(),
            Some(SignupDraft {
                name: Some("Иван".to_string()),
                timezone: None,
                stage: SignupStage::Name,
                prompt_message_id: Some(7),
                revision: Some("0000000000000001".to_string()),
            })
        );

        assert!(db.end_signup_draft(42, "0000000000000001").await.unwrap());
        assert!(matches!(
            db.start_signup_draft(
                42,
                Some("Новое"),
                9,
                "0000000000000002",
                expires
            )
            .await
            .unwrap(),
            SignupStart::Started(_)
        ));
        assert_eq!(
            db.signup_draft(42, now).await.unwrap().unwrap().revision.as_deref(),
            Some("0000000000000002")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Два одновременных начала оставляют ровно одну живую попытку: транзакция
    /// `BEGIN IMMEDIATE` сериализует их, второй видит первую и не перетирает.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_starts_keep_one_live_draft() {
        let (db, path) = test_db("signup-draft-concurrent").await;
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);

        let blocker = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let first = db.clone();
        let second = db.clone();
        let a = tokio::spawn(async move {
            first
                .start_signup_draft(
                    42,
                    Some("Иван"),
                    7,
                    "0000000000000001",
                    expires,
                )
                .await
        });
        let b = tokio::spawn(async move {
            second
                .start_signup_draft(
                    42,
                    Some("Пётр"),
                    8,
                    "0000000000000002",
                    expires,
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(!a.is_finished() && !b.is_finished());
        blocker.commit().await.unwrap();

        let results = [a.await.unwrap().unwrap(), b.await.unwrap().unwrap()];
        let started = results
            .iter()
            .find_map(|result| match result {
                SignupStart::Started(draft) => Some(draft.revision.clone()),
                _ => None,
            })
            .expect("одно начало должно создать попытку");
        assert_eq!(
            results
                .iter()
                .filter(|result| matches!(result, SignupStart::Live(_)))
                .count(),
            1
        );
        assert_eq!(
            db.signup_draft(42, now).await.unwrap().unwrap().revision,
            started
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn signup_draft_expiry_and_unknown_user() {
        let (db, path) = test_db("signup-draft-expiry").await;
        let now = Utc::now().trunc_subsecs(0);
        let revision = "0000000000000001";

        // Строки users нет: черновик не создаётся.
        assert!(matches!(
            db.start_signup_draft(
                99,
                Some("Иван"),
                1,
                revision,
                now + TimeDelta::minutes(15)
            )
            .await
            .unwrap(),
            SignupStart::NoUser
        ));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM signup_drafts")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(count, 0);

        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        assert!(matches!(
            db.start_signup_draft(
                42,
                Some("Иван"),
                1,
                revision,
                now - TimeDelta::minutes(1)
            )
            .await
            .unwrap(),
            SignupStart::Started(_)
        ));
        assert_eq!(db.signup_draft(42, now).await.unwrap(), None);
        assert!(
            !db.set_signup_name(42, revision, "Иван Петров", now, now + TimeDelta::minutes(15))
                .await
                .unwrap()
        );
        assert!(
            !db.set_signup_prompt(42, revision, SignupStage::Name, 2, now)
                .await
                .unwrap()
        );

        // Новое начало снова с шага имени и без имени из профиля.
        assert!(matches!(
            db.start_signup_draft(
                42,
                None,
                3,
                "0000000000000002",
                now + TimeDelta::minutes(15)
            )
            .await
            .unwrap(),
            SignupStart::Started(_)
        ));
        assert_eq!(
            db.signup_draft(42, now).await.unwrap(),
            Some(SignupDraft {
                name: None,
                timezone: None,
                stage: SignupStage::Name,
                prompt_message_id: Some(3),
                revision: Some("0000000000000002".to_string()),
            })
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Новое начало сверяет срок прежней попытки по часам уже после получения
    /// блокировки: истёкшая за время ожидания строка заменяется, а не остаётся
    /// живой с прежней ревизией.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn start_expiry_is_checked_after_lock() {
        let (db, path) = test_db("signup-start-expiry-lock").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::seconds(1);
        db.upsert_user(&user(44, None, "Иван")).await.unwrap();
        db.start_signup_draft(44, Some("Иван"), 5, "0000000000000005", expires)
            .await
            .unwrap();

        // Пока новое начало ждёт блокировку, срок прежней попытки истекает.
        let blocker = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let waiting = db.clone();
        let task = tokio::spawn(async move {
            waiting
                .start_signup_draft(
                    44,
                    Some("Иван"),
                    6,
                    "0000000000000006",
                    Utc::now().trunc_subsecs(0) + TimeDelta::minutes(15),
                )
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "начало должно ждать блокировку");
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        blocker.commit().await.unwrap();

        assert!(matches!(
            task.await.unwrap().unwrap(),
            SignupStart::Started(_)
        ));
        let draft = db.signup_draft(44, Utc::now()).await.unwrap().unwrap();
        assert_eq!(draft.revision.as_deref(), Some("0000000000000006"));
        assert_eq!(draft.prompt_message_id, Some(6));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Подтверждение чата — часть транзакции провижининга: кнопка из другого
    /// сообщения или ревизии, просроченная строка и новое начало не создают
    /// кабинет.
    #[tokio::test]
    async fn register_from_draft_checks_live_confirmation() {
        let (db, path) = test_db("register-from-draft").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);
        let seed = signup_seed("Europe/Moscow");
        let revision = "0000000000000007";
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        db.start_signup_draft(42, Some("Иван"), 7, revision, expires)
            .await
            .unwrap();
        db.set_signup_name(42, revision, "Иван Петров", now, expires)
            .await
            .unwrap();
        db.set_signup_timezone(42, revision, "Asia/Vladivostok", now, expires)
            .await
            .unwrap();

        // Кнопка из другого сообщения не создаёт кабинет и не трогает черновик.
        assert_eq!(
            db.register_tutor_from_draft(42, "Иван", &seed, 8, revision)
                .await
                .unwrap(),
            None
        );
        // Чужая ревизия тоже не подходит.
        assert_eq!(
            db.register_tutor_from_draft(42, "Иван", &seed, 7, "0000000000000008")
                .await
                .unwrap(),
            None
        );
        assert!(db.tutor_row(42).await.unwrap().is_none());
        assert!(db.signup_draft(42, now).await.unwrap().is_some());

        let created = db
            .register_tutor_from_draft(42, "Иван", &seed, 7, revision)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(created.created);
        assert_eq!(created.tutor, 42);
        // Черновик остаётся: повтор идемпотентен и берёт имя из той же строки.
        let repeated = db
            .register_tutor_from_draft(42, "Иван", &seed, 7, revision)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!repeated.created);
        assert_eq!(tutor_rows(&db).await.len(), 1);
        assert_eq!(
            db.tutor_row(42).await.unwrap().unwrap().name,
            "Иван Петров"
        );

        // Новое начало после отмены перетирает подтверждение и его сообщение.
        db.end_signup_draft(42, revision).await.unwrap();
        db.start_signup_draft(42, Some("Иван"), 9, "0000000000000009", expires)
            .await
            .unwrap();
        assert_eq!(
            db.register_tutor_from_draft(42, "Иван", &seed, 7, revision)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            db.tutor_row(42).await.unwrap().unwrap().name,
            "Иван Петров"
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Имя и часовой пояс для кабинета читаются из подтверждённой строки уже
    /// под блокировкой: запись, изменённая до получения блокировки, попадает в
    /// кабинет целиком, а не подменяется текстом, прочитанным раньше.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_from_draft_uses_persisted_snapshot_under_lock() {
        let (db, path) = test_db("register-from-draft-snapshot").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);
        let seed = signup_seed("Europe/Moscow");
        let revision = "000000000000000a";
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        db.start_signup_draft(42, Some("Иван"), 7, revision, expires)
            .await
            .unwrap();
        db.set_signup_name(42, revision, "Старое имя", now, expires)
            .await
            .unwrap();
        db.set_signup_timezone(42, revision, "Europe/Moscow", now, expires)
            .await
            .unwrap();

        let mut blocker = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let waiting = db.clone();
        let task = tokio::spawn(async move {
            waiting
                .register_tutor_from_draft(42, "Иван", &seed, 7, revision)
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "подтверждение должно ждать блокировку");
        sqlx::query(
            "UPDATE signup_drafts SET name = ?, timezone = ? WHERE user_id = 42",
        )
        .bind("Имя из базы")
        .bind("Asia/Novosibirsk")
        .execute(&mut *blocker)
        .await
        .unwrap();
        blocker.commit().await.unwrap();

        let created = task.await.unwrap().unwrap().unwrap().unwrap();
        assert!(created.created);
        assert_eq!(db.tutor_row(42).await.unwrap().unwrap().name, "Имя из базы");
        assert_eq!(
            db.scoped(42)
                .app_settings()
                .await
                .unwrap()
                .unwrap()
                .timezone,
            "Asia/Novosibirsk"
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Запоздавшая отправка экрана не привязывает свои кнопки к уже начатой
    /// новой попытке: ревизия и шаг сверяются в самом UPDATE.
    #[tokio::test]
    async fn late_signup_prompt_binding_keeps_the_new_attempt() {
        let (db, path) = test_db("signup-late-prompt").await;
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);

        db.start_signup_draft(
            42,
            Some("Иван"),
            7,
            "0000000000000001",
            expires,
        )
        .await
        .unwrap();
        // Пока старый экран отправлялся, попытку отменили и начали новую
        // с тем же сообщением.
        db.end_signup_draft(42, "0000000000000001").await.unwrap();
        db.start_signup_draft(
            42,
            Some("Иван"),
            7,
            "0000000000000002",
            expires,
        )
        .await
        .unwrap();

        assert!(
            !db.set_signup_prompt(42, "0000000000000001", SignupStage::Name, 8, now)
                .await
                .unwrap()
        );
        assert_eq!(
            db.signup_draft(42, now).await.unwrap().unwrap().prompt_message_id,
            Some(7)
        );
        assert_eq!(
            db.signup_draft(42, now)
                .await
                .unwrap()
                .unwrap()
                .revision
                .as_deref(),
            Some("0000000000000002")
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Срок проверяется по часам уже после получения блокировки: черновик,
    /// истёкший за время ожидания, не создаёт кабинет.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_from_draft_expiry_is_checked_after_lock() {
        let (db, path) = test_db("register-from-draft-expiry").await;
        let now = Utc::now().trunc_subsecs(0);
        let far = now + TimeDelta::minutes(15);
        db.upsert_user(&user(43, None, "Пётр")).await.unwrap();
        db.start_signup_draft(43, Some("Пётр"), 5, "0000000000000005", far)
            .await
            .unwrap();
        db.set_signup_name(43, "0000000000000005", "Иван Петров", now, far)
            .await
            .unwrap();
        db.set_signup_timezone(43, "0000000000000005", "Asia/Vladivostok", now, far)
            .await
            .unwrap();

        // Пока подтверждение ждёт блокировку, срок черновика всё ещё в будущем;
        // к моменту настоящей проверки он уже истёк.
        let mut blocker = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let waiting = db.clone();
        let seed = signup_seed("Europe/Moscow");
        let task = tokio::spawn(async move {
            waiting
                .register_tutor_from_draft(43, "Пётр", &seed, 5, "0000000000000005")
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "подтверждение должно ждать блокировку");
        let short = Utc::now().trunc_subsecs(0) + TimeDelta::seconds(1);
        sqlx::query("UPDATE signup_drafts SET expires_at = ? WHERE user_id = 43")
            .bind(short)
            .execute(&mut *blocker)
            .await
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        blocker.commit().await.unwrap();

        assert_eq!(task.await.unwrap().unwrap(), None);
        assert!(db.tutor_row(43).await.unwrap().is_none());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Отмена, получившая блокировку первой, выигрывает у уже идущего
    /// подтверждения: транзакция ждёт, затем видит удалённый черновик.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_from_draft_waits_for_lock_and_sees_cancel() {
        let (db, path) = test_db("register-from-draft-lock").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::minutes(15);
        db.upsert_user(&user(42, None, "Иван")).await.unwrap();
        db.start_signup_draft(42, Some("Иван"), 7, "0000000000000007", expires)
            .await
            .unwrap();
        db.set_signup_name(42, "0000000000000007", "Иван Петров", now, expires)
            .await
            .unwrap();
        db.set_signup_timezone(42, "0000000000000007", "Asia/Vladivostok", now, expires)
            .await
            .unwrap();

        let mut blocker = db.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let waiting = db.clone();
        let seed = signup_seed("Europe/Moscow");
        let task = tokio::spawn(async move {
            waiting
                .register_tutor_from_draft(42, "Иван", &seed, 7, "0000000000000007")
                .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(!task.is_finished(), "подтверждение должно ждать блокировку");
        sqlx::query("DELETE FROM signup_drafts WHERE user_id = 42")
            .execute(&mut *blocker)
            .await
            .unwrap();
        blocker.commit().await.unwrap();

        assert_eq!(task.await.unwrap().unwrap(), None);
        assert!(db.tutor_row(42).await.unwrap().is_none());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_concurrent_retries_create_one_workspace() {
        let (db, path) = test_db("register-concurrent").await;
        let seed = signup_seed("Europe/Moscow");

        let (first, second) = tokio::join!(
            db.register_tutor(42, "Иван", "Кабинет Ивана", &seed),
            db.register_tutor(42, "Иван", "Кабинет Ивана", &seed)
        );
        let first = first.unwrap().unwrap();
        let second = second.unwrap().unwrap();
        assert_eq!(first.tutor, 42);
        assert_eq!(second.tutor, 42);
        // Ровно один создал кабинет, второй увидел готовый.
        assert_ne!(first.created, second.created);

        assert_eq!(tutor_rows(&db).await.len(), 1);
        assert_eq!(app_settings_rows(&db).await.len(), 1);
        assert_eq!(payment_settings_rows(&db).await.len(), 1);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn register_and_invite_are_serialized() {
        let (db, path) = test_db("register-invite").await;
        let now = Utc::now().trunc_subsecs(0);
        seed_tutor(&db, 1, "Репетитор", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.scoped(1)
            .create_invite(
                "tok",
                "Иван",
                None,
                InviteKind::Student,
                now,
                now + TimeDelta::days(1),
            )
            .await
            .unwrap();

        let seed = signup_seed("Europe/Moscow");
        let tutor_db = db.scoped(1);
        let (signup, invite) = tokio::join!(
            db.register_tutor(10, "Иван", "Кабинет Ивана", &seed),
            tutor_db.accept_invite("tok", 10, now)
        );
        let signup = signup.unwrap();
        // Внешний отказ приглашения — `role_conflict`; внутренний — отказ ссылки.

        let signup_won = match &signup {
            Ok(workspace) => {
                assert!(workspace.created);
                assert_eq!(workspace.tutor, 10);
                true
            }
            Err(SignupRefusal::ExistingRole) => false,
            other => panic!("неожиданный исход регистрации: {other:?}"),
        };
        match (&invite, signup_won) {
            (Err(err), true) => {
                let text = format!("{err:#}");
                assert!(text.contains("role_conflict"), "{text}");
            }
            (Ok(Ok(_)), false) => {}
            _ => panic!("регистрация и приглашение не сериализовались"),
        }

        let role = db.user_role(10).await.unwrap().unwrap();
        if signup_won {
            assert_eq!(role.role, Some(AccountRole::Tutor));
            assert_eq!(role.active_tutor_id, Some(10));
            let students: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM students WHERE user_id = 10")
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(students, 0);
            let used: Option<i64> =
                sqlx::query_scalar("SELECT used_by FROM invites WHERE token = 'tok'")
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(used, None);
            assert_eq!(
                db.tutor_row(10).await.unwrap().unwrap().status,
                TutorStatus::Active
            );
        } else {
            assert_eq!(role.role, Some(AccountRole::Student));
            assert_eq!(role.active_tutor_id, Some(1));
            let rows: Vec<(i64, Option<i64>)> =
                sqlx::query_as("SELECT id, owner_id FROM students WHERE user_id = 10")
                    .fetch_all(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].1, Some(1));
            assert!(db.tutor_row(10).await.unwrap().is_none());
        }
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn register_isolates_new_workspace_settings() {
        let (db, path) = test_db("register-isolate").await;
        seed_tutor(&db, 1, "Репетитор", "active").await;
        db.scoped(1)
            .ensure_app_settings(&signup_seed("Europe/Moscow"))
            .await
            .unwrap();
        db.scoped(1).set_payment_phone(Some("+1")).await.unwrap();
        // Полный снимок первого кабинета: новая запись не меняет ни одной колонки.
        let first_settings = app_settings_rows(&db).await;
        let first_payment = payment_settings_rows(&db).await;
        assert_eq!(first_settings.len(), 1);
        assert_eq!(first_payment.len(), 1);

        let workspace = db
            .register_tutor(42, "Иван", "Кабинет Ивана", &signup_seed("Asia/Vladivostok"))
            .await
            .unwrap()
            .unwrap();
        assert!(workspace.created);

        let settings = app_settings_rows(&db).await;
        assert_eq!(settings.len(), 2);
        assert_eq!(
            settings.iter().find(|row| row.0 == Some(1)).unwrap(),
            &first_settings[0]
        );
        let second = settings.iter().find(|row| row.0 == Some(42)).unwrap();
        assert_eq!(second.2, "Asia/Vladivostok");

        assert_eq!(
            db.scoped(1).payment_settings().await.unwrap().phone.as_deref(),
            Some("+1")
        );
        assert_eq!(
            db.scoped(42).payment_settings().await.unwrap(),
            PaymentSettings::default()
        );
        let payments = payment_settings_rows(&db).await;
        assert_eq!(payments.len(), 2);
        assert_eq!(
            payments.iter().find(|row| row.0 == Some(1)).unwrap(),
            &first_payment[0]
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM payment_settings WHERE owner_id IN (1, 42)"
            )
            .fetch_one(&db.pool)
            .await
            .unwrap(),
            2
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_reactivation_keeps_role() {
        let (db, path) = test_db("role-reactivate").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        let student = db.add_student(10, "Иван", None).await.unwrap();
        db.deactivate_student(10).await.unwrap();

        let again = db.add_student(10, "Иван", None).await.unwrap();
        assert_eq!(again.id, student.id);
        assert!(again.active);
        assert_eq!(db.user_role(10).await.unwrap().unwrap().role, Some(AccountRole::Student));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn creation_paths_refuse_second_role() {
        let (db, path) = test_db("role-creation").await;
        let now = Utc::now().trunc_subsecs(0);
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.add_student(10, "Иван", None).await.unwrap();

        let token = crate::invite::new_token();
        db.create_invite(
            &token,
            "Ольга",
            None,
            InviteKind::Parent,
            now,
            now + TimeDelta::days(7),
        )
        .await
        .unwrap();
        assert_eq!(
            db.accept_parent_invite(&token, 10, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::AlreadyStudent
        );
        assert!(db.parent_by_user_id(10).await.unwrap().is_none());
        let used_by: Option<i64> =
            sqlx::query_scalar("SELECT used_by FROM invites WHERE token = ?")
                .bind(&token)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(used_by, None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn tutor_resolves_owner_self() {
        let (db, path) = test_db("role-own").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        assert_eq!(db.active_tutor(1).await.unwrap(), Some(1));
        seed_tutor(&db, 2, "Второй", "suspended").await;
        assert_eq!(db.active_tutor(2).await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_resolves_membership() {
        let (db, path) = test_db("role-transition").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.add_student(10, "Иван", None).await.unwrap();

        // Путь создания уже знает кабинет: единственный активный репетитор
        // получает строку сразу.
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM students WHERE user_id = 10")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));
        assert_eq!(db.tutors_of_user(10).await.unwrap(), vec![1]);
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(1));
        // Резолвер только читает: выбор из членств не записывается.
        assert_eq!(db.user_role(10).await.unwrap().unwrap().active_tutor_id, None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn multiple_memberships_use_active_tutor() {
        let (db, path) = test_db("role-multiple").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_parent_row(&db, 10, Some(2), true).await;

        assert_eq!(db.tutors_of_user(10).await.unwrap(), vec![1, 2]);
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(1));
        assert_eq!(db.user_role(10).await.unwrap().unwrap().active_tutor_id, None);
        db.set_active_tutor(10, 2).await.unwrap();
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(2));

        // Два активных кабинета: строку без владельца не угадываем.
        seed_student_row(&db, 11, None, true).await;
        assert!(db.tutors_of_user(11).await.unwrap().is_empty());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn suspended_tutor_is_not_served() {
        let (db, path) = test_db("role-suspended").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "suspended").await;
        seed_student_row(&db, 10, Some(2), true).await;

        assert!(db.tutors_of_user(10).await.unwrap().is_empty());
        assert_eq!(db.active_tutor(10).await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn can_register_frees_a_stranger() {
        let (db, path) = test_db("register-stranger").await;
        // Строки `users` ещё нет — роль тоже свободна.
        assert!(db.can_register(777).await.unwrap());
        db.upsert_user(&user(777, None, "Анна")).await.unwrap();
        assert!(db.can_register(777).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn can_register_refuses_a_member_even_inactive() {
        let (db, path) = test_db("register-member").await;
        pupil(&db, 10, "Иван").await;
        assert!(!db.can_register(10).await.unwrap());
        // Неактивное членство тоже занимает роль.
        db.deactivate_student(10).await.unwrap();
        assert!(!db.can_register(10).await.unwrap());

        db.upsert_user(&user(20, None, "Ольга")).await.unwrap();
        add_parent(&db.pool, 20, "Ольга", Utc::now().trunc_subsecs(0), None)
            .await
            .unwrap();
        assert!(!db.can_register(20).await.unwrap());

        // Членство в другом кабинете запрещает роль так же, как в единственном.
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 11, Some(2), true).await;
        assert!(!db.can_register(11).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn can_register_refuses_ambiguous_and_roleless_rows() {
        let (db, path) = test_db("register-rows").await;
        pupil(&db, 10, "Иван").await;
        sqlx::query("UPDATE users SET legacy_ambiguous = 1 WHERE id = ?")
            .bind(10)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(!db.can_register(10).await.unwrap());

        // Старый писатель мог оставить строку без роли: сама строка уже запрещает.
        pupil(&db, 11, "Пётр").await;
        sqlx::query("UPDATE users SET role = NULL WHERE id = ?")
            .bind(11)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(!db.can_register(11).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn can_register_refuses_a_tutor_any_status() {
        let (db, path) = test_db("register-tutor").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        assert!(!db.can_register(1).await.unwrap());
        // Приостановленный кабинет тоже занимает id.
        seed_tutor(&db, 2, "Второй", "suspended").await;
        assert!(!db.can_register(2).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn transitional_null_owner_requires_sole_active_tutor() {
        let (db, path) = test_db("role-null-sole").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "suspended").await;
        seed_student_row(&db, 10, None, true).await;

        // Активный кабинет один, но всего их два: NULL-владельца не угадываем.
        assert!(db.tutors_of_user(10).await.unwrap().is_empty());
        assert_eq!(db.active_tutor(10).await.unwrap(), None);

        // Единственный оставшийся кабинет приостановлен: тоже не он.
        sqlx::query("DELETE FROM tutors WHERE id = 1")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(db.tutors_of_user(10).await.unwrap().is_empty());
        assert_eq!(db.active_tutor(10).await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn active_tutors_lists_active_only() {
        let (db, path) = test_db("active-tutors").await;
        db.bootstrap_owner(1).await.unwrap();
        seed_tutor(&db, 9, "Второй", "active").await;
        seed_tutor(&db, 8, "Третий", "suspended").await;

        assert_eq!(db.active_tutors().await.unwrap(), vec![1, 9]);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn active_tutor_does_not_overwrite_explicit_selection() {
        let (db, path) = test_db("role-explicit").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_parent_row(&db, 10, Some(2), true).await;

        // Явный выбор родительского кабинета новее порядка членств.
        db.set_active_tutor(10, 2).await.unwrap();
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(2));
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(2));
        assert_eq!(
            db.user_role(10).await.unwrap().unwrap().active_tutor_id,
            Some(2)
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn ambiguous_user_uses_stored_tutor() {
        let (db, path) = test_db("role-legacy").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_student_row(&db, 10, Some(1), false).await;
        seed_parent_row(&db, 10, Some(1), false).await;
        sqlx::query(
            "UPDATE users SET role = NULL, legacy_ambiguous = 1, active_tutor_id = 1 WHERE id = 10",
        )
        .execute(&db.pool)
        .await
        .unwrap();

        // Старая пара: сохранённый кабинет обслуживает, даже если обе строки убраны.
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(1));
        sqlx::query("UPDATE users SET active_tutor_id = NULL WHERE id = 10")
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(db.active_tutor(10).await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stranger_has_no_tutor() {
        let (db, path) = test_db("role-stranger").await;
        db.upsert_user(&user(50, None, "Посторонний")).await.unwrap();
        assert_eq!(db.active_tutor(50).await.unwrap(), None);
        assert_eq!(db.active_tutor(999).await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn groups_upsert_and_membership() {
        let path = std::env::temp_dir().join(format!("bot-test-groups-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        let p = db.upsert_group("Python").await.unwrap();
        let again = db.upsert_group("  python ").await.unwrap();
        assert_eq!(again.id, p.id);
        assert_eq!(again.name, "Python");
        let a = db.upsert_group("Питон").await.unwrap();
        let b = db.upsert_group("питон").await.unwrap();
        assert_eq!(a.id, b.id);
        assert_ne!(a.id, p.id);

        let names: Vec<_> = db
            .groups()
            .await
            .unwrap()
            .into_iter()
            .map(|g| g.name)
            .collect();
        assert_eq!(names, ["Python", "Питон"]);
        assert_eq!(db.group_by_id(p.id).await.unwrap().unwrap().name, "Python");
        assert!(db.group_by_id(999).await.unwrap().is_none());

        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        assert!(db.toggle_member(p.id, ivan.id).await.unwrap());
        assert_eq!(db.group_member_ids(p.id).await.unwrap(), [ivan.id]);
        assert!(!db.toggle_member(p.id, ivan.id).await.unwrap());
        assert!(db.group_member_ids(p.id).await.unwrap().is_empty());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_lesson_minutes_set_clear_and_check() {
        let path =
            std::env::temp_dir().join(format!("bot-test-group-minutes-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();

        // Новая группа без длительности (INSERT RETURNING).
        let p = db.upsert_group("Python").await.unwrap();
        assert_eq!(p.lesson_minutes, None);

        // Установка и чтение всеми способами.
        assert!(db.set_group_lesson_minutes(p.id, Some(45)).await.unwrap());
        assert_eq!(
            db.group_by_id(p.id).await.unwrap().unwrap().lesson_minutes,
            Some(45)
        );
        assert_eq!(
            db.groups()
                .await
                .unwrap()
                .into_iter()
                .find(|g| g.id == p.id)
                .unwrap()
                .lesson_minutes,
            Some(45)
        );
        // Повторный upsert находит существующую группу и сохраняет длительность.
        let again = db.upsert_group("  python ").await.unwrap();
        assert_eq!(again.id, p.id);
        assert_eq!(again.lesson_minutes, Some(45));

        // CHECK в базе: ноль и отрицательная длительность не записываются.
        assert!(db.set_group_lesson_minutes(p.id, Some(0)).await.is_err());
        assert!(db.set_group_lesson_minutes(p.id, Some(-10)).await.is_err());
        assert_eq!(
            db.group_by_id(p.id).await.unwrap().unwrap().lesson_minutes,
            Some(45)
        );

        // None стирает длительность.
        assert!(db.set_group_lesson_minutes(p.id, None).await.unwrap());
        assert_eq!(
            db.group_by_id(p.id).await.unwrap().unwrap().lesson_minutes,
            None
        );
        assert_eq!(
            db.upsert_group("Python").await.unwrap().lesson_minutes,
            None
        );

        // Несуществующая группа — false.
        assert!(!db.set_group_lesson_minutes(999, Some(60)).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_lessons_and_recipients() {
        let path =
            std::env::temp_dir().join(format!("bot-test-recipients-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let mut students = Vec::new();
        for (id, name) in [(1, "Мария"), (2, "Иван"), (3, "Пётр")] {
            db.upsert_user(&user(id, None, name)).await.unwrap();
            students.push(db.add_student(id, name, None).await.unwrap());
        }
        let g = db.upsert_group("Python").await.unwrap();
        for s in &students {
            db.toggle_member(g.id, s.id).await.unwrap();
        }
        db.deactivate_student(3).await.unwrap();

        let Booking::Added(one) = db
            .add_lessons(Who::Student(students[0].id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("ожидалась запись");
        };
        assert_eq!(db.lesson_recipients(one[0].id).await.unwrap(), [1]);

        let Booking::Added(l) = db
            .add_lessons(Who::Group(g.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("ожидалась запись");
        };
        assert_eq!(l[0].group_id, Some(g.id));
        assert_eq!(l[0].student_id, None);
        assert_eq!(db.lesson_recipients(l[0].id).await.unwrap(), [2, 1]);

        assert!(matches!(
            db.add_lessons(Who::Student(students[1].id), &[at(12, 13)]).await.unwrap(),
            Booking::Conflicts(c) if c == [at(12, 13)]
        ));
        assert!(matches!(
            db.add_lessons(Who::Group(g.id), &[at(10, 11)]).await.unwrap(),
            Booking::Conflicts(c) if c == [at(10, 11)]
        ));

        db.cancel_lesson(l[0].id).await.unwrap();
        assert_eq!(db.lesson_recipients(l[0].id).await.unwrap(), [2, 1]);

        db.deactivate_student(1).await.unwrap();
        assert!(db.lesson_recipients(one[0].id).await.unwrap().is_empty());
        assert!(db.lesson_recipients(999).await.unwrap().is_empty());

        let both_null = sqlx::query("INSERT INTO lessons (starts_at, ends_at) VALUES (?, ?)")
            .bind(at(15, 16).start)
            .bind(at(15, 16).end)
            .execute(&db.pool)
            .await;
        assert!(both_null.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn group_lessons_in_reads() {
        let path =
            std::env::temp_dir().join(format!("bot-test-group-reads-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        let mut students = Vec::new();
        for (id, name) in [(1, "Иван"), (2, "Мария")] {
            db.upsert_user(&user(id, None, name)).await.unwrap();
            students.push(db.add_student(id, name, None).await.unwrap());
        }
        let (ivan, maria) = (&students[0], &students[1]);
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();

        let Booking::Added(own) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("ожидалась запись");
        };
        let Booking::Added(group) = db
            .add_lessons(Who::Group(g.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("ожидалась запись");
        };

        let mine = db
            .student_lessons_from(ivan.id, at(0, 1).start)
            .await
            .unwrap();
        let titles: Vec<_> = mine.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["Иван", "👥 Python"]);
        let ids: Vec<_> = mine.iter().map(|l| l.id).collect();
        assert_eq!(ids, [own[0].id, group[0].id]);
        assert!(
            db.student_lessons_from(maria.id, at(0, 1).start)
                .await
                .unwrap()
                .is_empty()
        );

        let l = db.lesson(group[0].id).await.unwrap().unwrap();
        assert_eq!(l.title, "👥 Python");
        assert_eq!(l.group_id, Some(g.id));
        assert_eq!(l.student_id, None);

        let week = db
            .lessons_between(at(9, 10).start, at(14, 15).start)
            .await
            .unwrap();
        let titles: Vec<_> = week.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(titles, ["Иван", "👥 Python"]);

        let Booking::Added(gseries) = db
            .add_lessons(Who::Group(g.id), &[at(16, 17), at(18, 19)])
            .await
            .unwrap()
        else {
            panic!("ожидалась запись");
        };
        let sid = gseries[0].series_id.unwrap();
        let from_second = db.series_lessons_from(sid, at(18, 19).start).await.unwrap();
        assert_eq!(from_second.len(), 1);
        assert_eq!(from_second[0].id, gseries[1].id);
        let all = db.series_lessons_from(sid, at(16, 17).start).await.unwrap();
        assert_eq!(all.len(), 2);
        for l in &all {
            assert_eq!(l.title, "👥 Python");
            assert_eq!(l.group_id, Some(g.id));
            assert_eq!(l.student_id, None);
        }
        let Booking::Added(sseries) = db
            .add_lessons(Who::Student(ivan.id), &[at(20, 21), at(22, 23)])
            .await
            .unwrap()
        else {
            panic!("ожидалась запись");
        };
        let sl = db
            .series_lessons_from(sseries[0].series_id.unwrap(), at(20, 21).start)
            .await
            .unwrap();
        assert_eq!(sl.len(), 2);
        assert!(sl.iter().all(|l| l.title == "Иван" && l.group_id.is_none()));

        db.deactivate_student(1).await.unwrap();
        let upcoming = db
            .upcoming_lessons(at(9, 10).start, at(12, 13).start)
            .await
            .unwrap();
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].lesson_id, group[0].id);
        assert_eq!(upcoming[0].title, "👥 Python");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lessons_booking_and_busy_intervals() {
        let path = std::env::temp_dir().join(format!("bot-test-booking-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();

        // Разовый урок: series_id пустой.
        let Booking::Added(one) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].series_id, None);

        // Серия: общий series_id — id первого урока.
        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[at(12, 13), at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert!(series.iter().all(|l| l.series_id == Some(series[0].id)));

        // Пересечения считаются так же, как в Interval::overlaps: вплотную не мешает.
        assert_eq!(
            db.busy_intervals(at(9, 10).start, at(9, 10).end)
                .await
                .unwrap(),
            []
        );
        assert_eq!(
            db.busy_intervals(at(11, 12).start, at(11, 12).end)
                .await
                .unwrap(),
            []
        );
        assert_eq!(
            db.busy_intervals(at(10, 13).start, at(10, 13).end)
                .await
                .unwrap(),
            [at(10, 11), at(12, 13)]
        );

        // Конфликт хотя бы у одного урока: не записывается ни один, даже свободный.
        let Booking::Conflicts(conflicts) = db
            .add_lessons(Who::Student(ivan.id), &[at(16, 17), at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("занятое время не должно записаться");
        };
        assert_eq!(conflicts, [at(14, 15)]);
        assert_eq!(
            db.busy_intervals(at(16, 17).start, at(16, 17).end)
                .await
                .unwrap(),
            []
        );

        // Отменённый урок время не занимает.
        sqlx::query("UPDATE lessons SET status = 'cancelled' WHERE id = ?")
            .bind(one[0].id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            db.busy_intervals(at(10, 11).start, at(10, 11).end)
                .await
                .unwrap(),
            []
        );
        assert!(matches!(
            db.add_lessons(Who::Student(ivan.id), &[at(10, 11)])
                .await
                .unwrap(),
            Booking::Added(_)
        ));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn upcoming_lessons_with_sent_reminders() {
        let path =
            std::env::temp_dir().join(format!("bot-test-reminders-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let maria = db.add_student(2, "Мария", None).await.unwrap();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.add_lessons(Who::Student(maria.id), &[at(12, 13)])
            .await
            .unwrap();
        // Урок ученицы, убранной из списка, не напоминается.
        db.deactivate_student(maria.user_id).await.unwrap();

        // Граница: урок ровно в `to` входит, ровно в `from` — уже нет.
        assert!(
            db.upcoming_lessons(at(8, 9).start, at(8, 9).end)
                .await
                .unwrap()
                .is_empty()
        );
        let upcoming = db
            .upcoming_lessons(at(9, 10).start, at(9, 10).end)
            .await
            .unwrap();
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].lesson_id, lessons[0].id);
        assert_eq!(upcoming[0].title, "Иван");
        assert_eq!(upcoming[0].sent_min, None);
        assert!(
            db.upcoming_lessons(at(10, 13).start, at(10, 13).end)
                .await
                .unwrap()
                .is_empty()
        );

        // sent_min — самое близкое к уроку отправленное напоминание; повтор не ломается.
        db.mark_reminded(lessons[0].id, 1440).await.unwrap();
        db.mark_reminded(lessons[0].id, 30).await.unwrap();
        db.mark_reminded(lessons[0].id, 30).await.unwrap();
        let upcoming = db
            .upcoming_lessons(at(9, 13).start, at(9, 13).end)
            .await
            .unwrap();
        assert_eq!(upcoming[0].sent_min, Some(30));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Урок в день `day` ноября 2026 с 10 до 11 по UTC.
    fn nov(day: u32) -> UtcInterval {
        use chrono::TimeZone;
        Interval::new(
            Utc.with_ymd_and_hms(2026, 11, day, 10, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, day, 11, 0, 0).unwrap(),
        )
    }

    #[tokio::test]
    async fn lessons_by_period_and_cancellation() {
        use crate::models::LessonStatus;

        let path = std::env::temp_dir().join(format!("bot-test-cancel-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let maria = db.add_student(2, "Мария", None).await.unwrap();
        assert_eq!(
            db.student_by_user_id(2).await.unwrap().unwrap().id,
            maria.id
        );
        assert!(db.student_by_user_id(3).await.unwrap().is_none());

        // Серия Ивана по вторникам и разовый урок Марии между ними.
        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10), nov(17), nov(24)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(one) = db
            .add_lessons(Who::Student(maria.id), &[nov(5)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        // Период: по порядку, с именем ученика, конец не включается.
        let week = db
            .lessons_between(nov(3).start, nov(10).start)
            .await
            .unwrap();
        let names: Vec<_> = week.iter().map(|l| l.title.as_str()).collect();
        assert_eq!(names, ["Иван", "Мария"]);
        assert_eq!(week[1].student_id, Some(maria.id));

        // Уроки ученика: только свои и не раньше `from`.
        let ivan_from_10 = db
            .student_lessons_from(ivan.id, nov(10).start)
            .await
            .unwrap();
        assert_eq!(ivan_from_10.len(), 3);
        assert!(ivan_from_10.iter().all(|l| l.student_id == Some(ivan.id)));

        // Разовый урок: отменяется один раз и освобождает время.
        assert!(db.cancel_lesson(one[0].id).await.unwrap());
        assert!(!db.cancel_lesson(one[0].id).await.unwrap());
        assert_eq!(
            db.lesson(one[0].id).await.unwrap().unwrap().status,
            LessonStatus::Cancelled
        );
        assert_eq!(
            db.busy_intervals(nov(5).start, nov(5).end).await.unwrap(),
            []
        );

        // Серия с третьего урока: первые два остаются.
        let series_id = series[0].series_id.unwrap();
        let cancelled = db.cancel_series(series_id, nov(17).start).await.unwrap();
        assert_eq!(cancelled, [nov(17).start, nov(24).start]);
        let left: Vec<_> = db
            .student_lessons_from(ivan.id, nov(1).start)
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.starts_at)
            .collect();
        assert_eq!(left, [nov(3).start, nov(10).start]);
        // Повторная отмена серии ничего не находит, а освободившееся время снова берётся.
        assert!(
            db.cancel_series(series_id, nov(17).start)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            db.add_lessons(Who::Student(maria.id), &[nov(24)])
                .await
                .unwrap(),
            Booking::Added(_)
        ));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Урок в день `day` ноября 2026 с `start` до `end` часов по UTC.
    fn nov_at(day: u32, start: u32, end: u32) -> UtcInterval {
        use chrono::TimeZone;
        Interval::new(
            Utc.with_ymd_and_hms(2026, 11, day, start, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2026, 11, day, end, 0, 0).unwrap(),
        )
    }

    #[tokio::test]
    async fn moving_lessons() {
        let path = std::env::temp_dir().join(format!("bot-test-move-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let maria = db.add_student(2, "Мария", None).await.unwrap();

        // Серия Ивана по вторникам 10–11 и урок Марии в среду 12–13.
        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10), nov(17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.add_lessons(Who::Student(maria.id), &[nov_at(11, 12, 13)])
            .await
            .unwrap();
        let series_id = series[0].series_id.unwrap();

        // Ищутся только уроки серии с выбранного.
        let from_10: Vec<_> = db
            .series_lessons_from(series_id, nov(10).start)
            .await
            .unwrap()
            .into_iter()
            .map(|l| l.id)
            .collect();
        assert_eq!(from_10, [series[1].id, series[2].id]);

        // Серия со второго урока на полчаса позже: урок задевает своё старое место,
        // и это не мешает.
        let half_hour = |l: &Lesson| LessonMove {
            lesson_id: l.id,
            from: l.starts_at,
            to: Interval::new(
                l.starts_at + chrono::TimeDelta::minutes(30),
                l.ends_at + chrono::TimeDelta::minutes(30),
            ),
        };
        let moves: Vec<_> = series[1..].iter().map(half_hour).collect();
        db.mark_reminded(series[1].id, 1440).await.unwrap();
        assert_eq!(db.move_lessons(&moves, &[]).await.unwrap(), Moving::Moved);
        let moved = db.lesson(series[1].id).await.unwrap().unwrap();
        assert_eq!(moved.starts_at, moves[0].to.start);
        assert_eq!(moved.series_id, Some(series_id));
        // Первый урок не тронут.
        assert_eq!(
            db.lesson(series[0].id).await.unwrap().unwrap().starts_at,
            nov(3).start
        );
        // Напоминание по старому времени забыто: по новому урок напомнится заново.
        let upcoming = db
            .upcoming_lessons(nov(10).start - chrono::TimeDelta::days(1), nov(10).end)
            .await
            .unwrap();
        assert_eq!(upcoming[0].sent_min, None);

        // Повторное нажатие: уроков на старом месте уже нет, второго сдвига не будет.
        assert_eq!(db.move_lessons(&moves, &[]).await.unwrap(), Moving::Stale);
        assert_eq!(
            db.lesson(series[2].id).await.unwrap().unwrap().starts_at,
            moves[1].to.start
        );

        // Один урок на занятое Марией время: отказ, урок на месте.
        let onto_maria = LessonMove {
            lesson_id: series[0].id,
            from: nov(3).start,
            to: nov_at(11, 12, 13),
        };
        assert_eq!(
            db.move_lessons(&[onto_maria], &[(series[0].id, None)])
                .await
                .unwrap(),
            Moving::Conflicts(vec![nov_at(11, 12, 13)])
        );
        let first = db.lesson(series[0].id).await.unwrap().unwrap();
        assert_eq!(first.starts_at, nov(3).start);
        assert_eq!(first.series_id, Some(series_id));

        // На свободное время: урок переносится и выходит из серии.
        let one = LessonMove {
            to: nov_at(4, 15, 16),
            ..onto_maria
        };
        assert_eq!(
            db.move_lessons(&[one], &[(series[0].id, None)])
                .await
                .unwrap(),
            Moving::Moved
        );
        let first = db.lesson(series[0].id).await.unwrap().unwrap();
        assert_eq!(first.starts_at, nov_at(4, 15, 16).start);
        assert_eq!(first.series_id, None);

        // Отмена переноса: урок на старом месте и снова в серии.
        let undo = LessonMove {
            lesson_id: series[0].id,
            from: nov_at(4, 15, 16).start,
            to: nov(3),
        };
        assert_eq!(
            db.move_lessons(&[undo], &[(series[0].id, Some(series_id))])
                .await
                .unwrap(),
            Moving::Moved
        );
        let first = db.lesson(series[0].id).await.unwrap().unwrap();
        assert_eq!(first.starts_at, nov(3).start);
        assert_eq!(first.series_id, Some(series_id));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn setting_lesson_ends() {
        let path = std::env::temp_dir().join(format!("bot-test-ends-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Мария")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let maria = db.add_student(2, "Мария", None).await.unwrap();

        // Серия Ивана по вторникам 10–11 и урок Марии во вторник 12–13.
        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10), nov(17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.add_lessons(Who::Student(maria.id), &[nov_at(3, 12, 13)])
            .await
            .unwrap();
        let series_id = series[0].series_id.unwrap();
        db.mark_reminded(series[0].id, 1440).await.unwrap();
        db.mark_reminded(series[0].id, 30).await.unwrap();

        let end = |l: &Lesson, minutes: i64| LessonEnd {
            lesson_id: l.id,
            starts_at: l.starts_at,
            old_end: l.ends_at,
            new_end: l.starts_at + TimeDelta::minutes(minutes),
        };

        // Один урок: меняется только конец; начало, серия и напоминания целы.
        assert_eq!(
            db.set_lesson_ends(&[end(&series[0], 90)]).await.unwrap(),
            Moving::Moved
        );
        let first = db.lesson(series[0].id).await.unwrap().unwrap();
        assert_eq!(first.starts_at, nov(3).start);
        assert_eq!(first.ends_at, nov(3).start + TimeDelta::minutes(90));
        assert_eq!(first.series_id, Some(series_id));
        // Напоминания не забыты: отправленные отметки остались (ср. move_lessons).
        let upcoming = db
            .upcoming_lessons(nov(3).start - TimeDelta::days(1), nov(3).end)
            .await
            .unwrap();
        assert_eq!(upcoming[0].sent_min, Some(30));

        // Пакет: оставшиеся уроки серии удлиняются, себе и друг другу не мешают.
        let batch: Vec<_> = series[1..].iter().map(|l| end(l, 90)).collect();
        assert_eq!(db.set_lesson_ends(&batch).await.unwrap(), Moving::Moved);
        for l in &series[1..] {
            let got = db.lesson(l.id).await.unwrap().unwrap();
            assert_eq!(got.starts_at, l.starts_at);
            assert_eq!(got.ends_at, l.starts_at + TimeDelta::minutes(90));
            assert_eq!(got.series_id, Some(series_id));
        }

        // Повторное нажатие теми же строками: конец уже другой — Stale.
        assert_eq!(db.set_lesson_ends(&batch).await.unwrap(), Moving::Stale);
        assert_eq!(
            db.lesson(series[1].id).await.unwrap().unwrap().ends_at,
            nov(10).start + TimeDelta::minutes(90)
        );

        // Конфликт хотя бы у одного урока: не записывается ничего, даже свободная строка.
        // Первый урок (уже 90 минут) тянется до 12:30 и задевает урок Марии 12–13.
        let first = db.lesson(series[0].id).await.unwrap().unwrap();
        let second = db.lesson(series[1].id).await.unwrap().unwrap();
        let conflict = LessonEnd {
            lesson_id: first.id,
            starts_at: first.starts_at,
            old_end: first.ends_at,
            new_end: first.starts_at + TimeDelta::minutes(150),
        };
        let free = LessonEnd {
            lesson_id: second.id,
            starts_at: second.starts_at,
            old_end: second.ends_at,
            new_end: second.starts_at + TimeDelta::minutes(120),
        };
        assert_eq!(
            db.set_lesson_ends(&[conflict, free]).await.unwrap(),
            Moving::Conflicts(vec![Interval::new(conflict.starts_at, conflict.new_end)])
        );
        assert_eq!(db.lesson(first.id).await.unwrap().unwrap().ends_at, first.ends_at);
        assert_eq!(db.lesson(second.id).await.unwrap().unwrap().ends_at, second.ends_at);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_ends_stale_and_check() {
        let path =
            std::env::temp_dir().join(format!("bot-test-ends-stale-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[nov(3), nov(10), nov(17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let end = |l: &Lesson, minutes: i64| LessonEnd {
            lesson_id: l.id,
            starts_at: l.starts_at,
            old_end: l.ends_at,
            new_end: l.starts_at + TimeDelta::minutes(minutes),
        };

        // Отменённый урок: блокировка не находит активный урок — Stale, конец прежний.
        db.cancel_lesson(series[0].id).await.unwrap();
        assert_eq!(
            db.set_lesson_ends(&[end(&series[0], 90)]).await.unwrap(),
            Moving::Stale
        );
        assert_eq!(db.lesson(series[0].id).await.unwrap().unwrap().ends_at, nov(3).end);

        // Перенесённый урок: начало уже другое — Stale, конец не тронут.
        let shifted = Interval::new(
            nov(10).start + TimeDelta::minutes(30),
            nov(10).end + TimeDelta::minutes(30),
        );
        db.move_lessons(
            &[LessonMove { lesson_id: series[1].id, from: nov(10).start, to: shifted }],
            &[],
        )
        .await
        .unwrap();
        assert_eq!(
            db.set_lesson_ends(&[end(&series[1], 90)]).await.unwrap(),
            Moving::Stale
        );
        let moved = db.lesson(series[1].id).await.unwrap().unwrap();
        assert_eq!(moved.starts_at, shifted.start);
        assert_eq!(moved.ends_at, shifted.end);

        // CHECK базы: конец не позже начала — ошибка, ничего не записано.
        let zero = LessonEnd { new_end: series[2].starts_at, ..end(&series[2], 90) };
        assert!(db.set_lesson_ends(&[zero]).await.is_err());
        let negative = LessonEnd {
            new_end: series[2].starts_at - TimeDelta::minutes(1),
            ..end(&series[2], 90)
        };
        assert!(db.set_lesson_ends(&[negative]).await.is_err());
        assert_eq!(db.lesson(series[2].id).await.unwrap().unwrap().ends_at, nov(17).end);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn stream_url_of_student_and_group() {
        let path =
            std::env::temp_dir().join(format!("bot-test-stream-url-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let g = db.upsert_group("Пятый класс").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        let Booking::Added(own) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(shared) = db
            .add_lessons(Who::Group(g.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        assert_eq!(db.stream_url(Who::Student(ivan.id)).await.unwrap(), None);
        let lesson = db.lesson(own[0].id).await.unwrap().unwrap();
        assert!(lesson.stream_url.is_none());

        let (student_url, group_url) = ("https://example.com/ivan", "https://example.com/group");
        assert!(
            db.set_stream_url(Who::Student(ivan.id), Some(student_url))
                .await
                .unwrap()
        );
        assert!(
            db.set_stream_url(Who::Group(g.id), Some(group_url))
                .await
                .unwrap()
        );
        assert!(
            !db.set_stream_url(Who::Student(999), Some(student_url))
                .await
                .unwrap()
        );
        assert!(!db.set_stream_url(Who::Group(999), None).await.unwrap());
        assert_eq!(
            db.stream_url(Who::Student(ivan.id))
                .await
                .unwrap()
                .as_deref(),
            Some(student_url)
        );
        assert_eq!(
            db.stream_url(Who::Group(g.id)).await.unwrap().as_deref(),
            Some(group_url)
        );

        let lesson = db.lesson(own[0].id).await.unwrap().unwrap();
        assert_eq!(lesson.stream_url.as_deref(), Some(student_url));
        let lesson = db.lesson(shared[0].id).await.unwrap().unwrap();
        assert_eq!(lesson.stream_url.as_deref(), Some(group_url));
        let mine = db
            .student_lessons_from(ivan.id, at(0, 1).start)
            .await
            .unwrap();
        let urls: Vec<_> = mine.iter().map(|l| l.stream_url.as_deref()).collect();
        assert_eq!(urls, [Some(student_url), Some(group_url)]);
        let upcoming = db
            .upcoming_lessons(at(0, 1).start, at(13, 14).start)
            .await
            .unwrap();
        let urls: Vec<_> = upcoming.iter().map(|l| l.stream_url.as_deref()).collect();
        assert_eq!(urls, [Some(student_url), Some(group_url)]);

        assert!(
            db.set_stream_url(Who::Student(ivan.id), None)
                .await
                .unwrap()
        );
        assert_eq!(db.stream_url(Who::Student(ivan.id)).await.unwrap(), None);
        let lesson = db.lesson(own[0].id).await.unwrap().unwrap();
        assert!(lesson.stream_url.is_none());
    }

    #[tokio::test]
    async fn board_url_of_student_and_group() {
        let path =
            std::env::temp_dir().join(format!("bot-test-board-url-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let g = db.upsert_group("Пятый класс").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        let Booking::Added(own) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(shared) = db
            .add_lessons(Who::Group(g.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        assert_eq!(db.board_url(Who::Student(ivan.id)).await.unwrap(), None);
        let lesson = db.lesson(own[0].id).await.unwrap().unwrap();
        assert!(lesson.board_url.is_none());
        assert_eq!(db.board_url(Who::Student(999)).await.unwrap(), None);

        let (student_url, group_url) = ("https://board.example/ivan", "https://board.example/group");
        assert!(
            db.set_board_url(Who::Student(ivan.id), Some(student_url))
                .await
                .unwrap()
        );
        assert!(
            db.set_board_url(Who::Group(g.id), Some(group_url))
                .await
                .unwrap()
        );
        assert!(
            !db.set_board_url(Who::Student(999), Some(student_url))
                .await
                .unwrap()
        );
        assert!(!db.set_board_url(Who::Group(999), None).await.unwrap());
        assert_eq!(
            db.board_url(Who::Student(ivan.id))
                .await
                .unwrap()
                .as_deref(),
            Some(student_url)
        );
        assert_eq!(
            db.board_url(Who::Group(g.id)).await.unwrap().as_deref(),
            Some(group_url)
        );

        let lesson = db.lesson(own[0].id).await.unwrap().unwrap();
        assert_eq!(lesson.board_url.as_deref(), Some(student_url));
        let lesson = db.lesson(shared[0].id).await.unwrap().unwrap();
        assert_eq!(lesson.board_url.as_deref(), Some(group_url));
        let mine = db
            .student_lessons_from(ivan.id, at(0, 1).start)
            .await
            .unwrap();
        let urls: Vec<_> = mine.iter().map(|l| l.board_url.as_deref()).collect();
        assert_eq!(urls, [Some(student_url), Some(group_url)]);
        let upcoming = db
            .upcoming_lessons(at(0, 1).start, at(13, 14).start)
            .await
            .unwrap();
        let urls: Vec<_> = upcoming.iter().map(|l| l.board_url.as_deref()).collect();
        assert_eq!(urls, [Some(student_url), Some(group_url)]);

        assert!(
            db.set_board_url(Who::Student(ivan.id), None)
                .await
                .unwrap()
        );
        assert_eq!(db.board_url(Who::Student(ivan.id)).await.unwrap(), None);
        let lesson = db.lesson(own[0].id).await.unwrap().unwrap();
        assert!(lesson.board_url.is_none());
    }

    /// Ссылка на доску не выходит за пределы кабинета: чужой ученик или группа
    /// не читаются и не меняются, а строка без владельца при двух кабинетах
    /// не угадывается.
    #[tokio::test]
    async fn board_url_is_scoped_to_owner() {
        let (db, path) = test_db("board-owner").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let first: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let second: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let group: i64 = sqlx::query_scalar(
            "INSERT INTO groups (name, owner_id) VALUES ('Группа', 2) RETURNING id",
        )
        .fetch_one(&db.pool)
        .await
        .unwrap();

        let first_db = db.scoped(1);
        let second_db = db.scoped(2);
        let url = "https://board.example/first";
        assert!(
            first_db
                .set_board_url(Who::Student(first), Some(url))
                .await
                .unwrap()
        );
        assert!(
            !second_db
                .set_board_url(Who::Student(first), Some("https://board.example/evil"))
                .await
                .unwrap()
        );
        assert_eq!(
            first_db
                .board_url(Who::Student(first))
                .await
                .unwrap()
                .as_deref(),
            Some(url)
        );
        assert_eq!(
            second_db.board_url(Who::Student(first)).await.unwrap(),
            None
        );
        assert!(
            first_db
                .can_manage_board(Who::Student(first))
                .await
                .unwrap()
        );
        assert!(
            !second_db
                .can_manage_board(Who::Student(first))
                .await
                .unwrap()
        );

        let group_url = "https://board.example/group";
        assert!(
            second_db
                .set_board_url(Who::Group(group), Some(group_url))
                .await
                .unwrap()
        );
        assert!(
            !first_db
                .set_board_url(Who::Group(group), Some("https://board.example/evil"))
                .await
                .unwrap()
        );
        assert_eq!(first_db.board_url(Who::Group(group)).await.unwrap(), None);
        assert_eq!(
            second_db
                .board_url(Who::Group(group))
                .await
                .unwrap()
                .as_deref(),
            Some(group_url)
        );

        // Строка без владельца при двух активных кабинетах не угадывается.
        seed_student_row(&db, 12, None, true).await;
        let unowned: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 12")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert!(
            !first_db
                .can_manage_board(Who::Student(unowned))
                .await
                .unwrap()
        );
        assert!(
            !first_db
                .set_board_url(Who::Student(unowned), Some(url))
                .await
                .unwrap()
        );
        assert_eq!(first_db.board_url(Who::Student(unowned)).await.unwrap(), None);

        // Общий дескриптор при двух активных кабинетах не выбирает владельца.
        for err in [
            db.board_url(Who::Student(first)).await.unwrap_err().to_string(),
            db.board_url(Who::Student(second)).await.unwrap_err().to_string(),
            db.board_url(Who::Group(group)).await.unwrap_err().to_string(),
        ] {
            assert!(err.contains("несколько кабинетов"), "{err}");
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Строка без владельца не угадывается кабинетом: её видит только общий
    /// дескриптор базы без кабинетов (переходный режим).
    #[tokio::test]
    async fn board_url_unowned_rows_are_not_guessed_by_a_tutor() {
        let (db, path) = test_db("board-unowned").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_student_row(&db, 10, None, true).await;
        let student: i64 =
            sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        let first = db.scoped(1);
        assert!(!first.can_manage_board(Who::Student(student)).await.unwrap());
        assert!(
            !first
                .set_board_url(Who::Student(student), Some("https://board.example/x"))
                .await
                .unwrap()
        );
        assert_eq!(first.board_url(Who::Student(student)).await.unwrap(), None);
        // Даже общий дескриптор с единственным активным кабинетом не угадывает строку.
        assert!(!db.can_manage_board(Who::Student(student)).await.unwrap());
        assert!(
            !db.set_board_url(Who::Student(student), Some("https://board.example/x"))
                .await
                .unwrap()
        );
        assert_eq!(db.board_url(Who::Student(student)).await.unwrap(), None);
        let _ = std::fs::remove_file(&path);
    }

    /// Урок и доска принадлежат кабинету: чужой урок нельзя открыть, чужого
    /// ученика или группу нельзя вести на доске; свои строки доступны каждому.
    #[tokio::test]
    async fn board_and_lesson_access_are_scoped_to_owner() {
        let (db, path) = test_db("board-lesson-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1 = db.scoped(1).student_by_user_id(10).await.unwrap().unwrap().id;
        let s2 = db.scoped(2).student_by_user_id(11).await.unwrap().unwrap().id;
        let g1 = db.scoped(1).upsert_group("Первый").await.unwrap();
        let g2 = db.scoped(2).upsert_group("Второй").await.unwrap();
        let Booking::Added(own) = db
            .scoped(1)
            .add_lessons(Who::Student(s1), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let l1 = own[0].id;
        let Booking::Added(foreign) = db
            .scoped(2)
            .add_lessons(Who::Student(s2), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let l2 = foreign[0].id;

        assert!(db.scoped(1).can_manage_lesson(l1).await.unwrap());
        assert!(db.scoped(2).can_manage_lesson(l2).await.unwrap());
        assert!(!db.scoped(1).can_manage_lesson(l2).await.unwrap());
        assert!(!db.scoped(2).can_manage_lesson(l1).await.unwrap());

        assert!(db.scoped(1).can_manage_board(Who::Student(s1)).await.unwrap());
        assert!(db.scoped(1).can_manage_board(Who::Group(g1.id)).await.unwrap());
        assert!(!db.scoped(1).can_manage_board(Who::Student(s2)).await.unwrap());
        assert!(!db.scoped(1).can_manage_board(Who::Group(g2.id)).await.unwrap());
        assert!(db.scoped(2).can_manage_board(Who::Student(s2)).await.unwrap());
        assert!(db.scoped(2).can_manage_board(Who::Group(g2.id)).await.unwrap());

        let url = "https://board.example/first";
        assert!(
            db.scoped(1)
                .set_board_url(Who::Student(s1), Some(url))
                .await
                .unwrap()
        );
        assert_eq!(
            db.scoped(1).board_url(Who::Student(s1)).await.unwrap().as_deref(),
            Some(url)
        );
        assert!(
            !db.scoped(1)
                .set_board_url(Who::Student(s2), Some("https://board.example/evil"))
                .await
                .unwrap()
        );
        assert_eq!(db.scoped(1).board_url(Who::Student(s2)).await.unwrap(), None);
        assert_no_fk_violations(&db).await;
        let _ = std::fs::remove_file(&path);
    }

    /// Созданные строки записываются за кабинетом: при втором кабинете ссылка
    /// на доску нового ученика или группы остаётся доступной создателю.
    #[tokio::test]
    async fn created_rows_keep_owner_for_board() {
        let (db, path) = test_db("board-created-owner").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        db.upsert_user(&user(12, None, "Оля")).await.unwrap();
        let first = db.scoped(1);
        let second = db.scoped(2);

        let student = first.add_student(10, "Иван", None).await.unwrap();
        let group = first.upsert_group("Python").await.unwrap();
        let web = first
            .create_web_student("Пётр", None, "89991234567")
            .await
            .unwrap()
            .unwrap();

        // Ученик по приглашению тоже принадлежит принявшему его кабинету.
        let now = Utc::now();
        sqlx::query(
            "INSERT INTO invites (token, name, kind, created_at, expires_at, owner_id)
             VALUES ('invited', 'Оля', 'student', ?, ?, 1)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(1))
        .execute(&db.pool)
        .await
        .unwrap();
        let invited = first
            .accept_invite("invited", 12, now)
            .await
            .unwrap()
            .unwrap()
            .value;

        for id in [student.id, web.student.id, invited.id] {
            let owner: Option<i64> =
                sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
                    .bind(id)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(owner, Some(1), "student {id}");
            assert!(first.can_manage_board(Who::Student(id)).await.unwrap());
            assert!(!second.can_manage_board(Who::Student(id)).await.unwrap());
        }
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM groups WHERE id = ?")
            .bind(group.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));
        assert!(first.can_manage_board(Who::Group(group.id)).await.unwrap());
        assert!(!second.can_manage_board(Who::Group(group.id)).await.unwrap());

        // Повторное добавление другим кабинетом создаёт свою строку: ученик
        // принадлежит обоим репетиторам, и строка первого не переходит второму.
        let again = second.add_student(10, "Иван", None).await.unwrap();
        assert_ne!(again.id, student.id);
        for (id, owner) in [(student.id, 1), (again.id, 2)] {
            let stored: Option<i64> =
                sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
                    .bind(id)
                    .fetch_one(&db.pool)
                    .await
                    .unwrap();
            assert_eq!(stored, Some(owner), "student {id}");
        }
        assert!(first.can_manage_board(Who::Student(student.id)).await.unwrap());
        assert!(!second.can_manage_board(Who::Student(student.id)).await.unwrap());
        assert!(second.can_manage_board(Who::Student(again.id)).await.unwrap());
        assert!(!first.can_manage_board(Who::Student(again.id)).await.unwrap());
        let _ = std::fs::remove_file(&path);
    }

    /// Владелец пишется только при вставке: повторное добавление существующей
    /// строки без владельца не усыновляет её кабинетом вызывающего. Проверяется
    /// в единственном законном режиме NULL-владельца — база без кабинетов.
    #[tokio::test]
    async fn readd_keeps_ownerless_student_ownerless() {
        let (db, path) = test_db("board-readd-ownerless").await;
        seed_student_row(&db, 10, None, false).await;

        let back = db
            .add_student(10, "Иван", Some("9 класс"))
            .await
            .unwrap();
        assert_eq!(back.user_id, 10);
        // Прочие поля повторной записи прежние: имя, заметка и реактивация.
        assert_eq!(back.name, "Иван");
        assert_eq!(back.note.as_deref(), Some("9 класс"));
        assert!(back.active);
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM students WHERE user_id = ?")
                .bind(10)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, None);
        let _ = std::fs::remove_file(&path);
    }

    /// Один пользователь — ученик двух репетиторов: второй кабинет получает свою
    /// строку, а не реактивирует чужую, и роль остаётся ученической.
    #[tokio::test]
    async fn add_student_same_user_two_tutors_gets_two_rows() {
        let (db, path) = test_db("people-two-tutors").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();

        let first = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let second = db.scoped(2).add_student(10, "Иван", None).await.unwrap();
        assert_ne!(first.id, second.id);
        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM students ORDER BY owner_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(first.id, Some(1)), (second.id, Some(2))]);
        let role: Option<String> = sqlx::query_scalar("SELECT role FROM users WHERE id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(role.as_deref(), Some("student"));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Членство в другом кабинете не блокирует приглашение: пользователь может
    /// быть учеником двух репетиторов, а активный кабинет переключается на новый.
    #[tokio::test]
    async fn accept_invite_allows_membership_in_another_tutor() {
        let (db, path) = test_db("people-invite-second").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.scoped(1).add_student(10, "Иван", None).await.unwrap();

        // `create_invite` пока не пишет владельца (слайс 7): приглашению кабинет
        // назначается напрямую, как в тестах доски.
        let now = Utc::now().trunc_subsecs(0);
        sqlx::query(
            "INSERT INTO invites (token, name, kind, created_at, expires_at, owner_id)
             VALUES ('second', 'Иван', 'student', ?, ?, 2)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(1))
        .execute(&db.pool)
        .await
        .unwrap();

        let student = db
            .scoped(2)
            .accept_invite("second", 10, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(
            "SELECT id, owner_id FROM students WHERE user_id = 10 ORDER BY owner_id",
        )
        .fetch_all(&db.pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].1, Some(1));
        assert_ne!(rows[0].0, student.id);
        assert_eq!(rows[1].0, student.id);
        assert_eq!(rows[1].1, Some(2));
        assert_eq!(db.active_tutor(10).await.unwrap(), Some(2));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Одинаковое имя группы — у каждого кабинета своя строка; поиск без учёта
    /// регистра остаётся в пределах кабинета.
    #[tokio::test]
    async fn group_names_repeat_per_tutor() {
        let (db, path) = test_db("people-groups").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;

        let first = db.scoped(1).upsert_group("Python").await.unwrap();
        let second = db.scoped(2).upsert_group("Python").await.unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!(
            db.scoped(1).upsert_group("python").await.unwrap().id,
            first.id
        );
        assert_eq!(
            db.scoped(2).upsert_group("PYTHON").await.unwrap().id,
            second.id
        );
        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT id, owner_id FROM groups ORDER BY owner_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(first.id, Some(1)), (second.id, Some(2))]);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Связка родитель-ученик не пересекает кабинет: своя пара связывается и
    /// повторяется, чужой ученик отвергается без записи, а отвязка чужой связки
    /// ничего не удаляет.
    #[tokio::test]
    async fn link_child_refuses_foreign_rows() {
        let (db, path) = test_db("people-link").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();

        let parent = db
            .scoped(1)
            .create_web_parent("Ольга", "89990000001")
            .await
            .unwrap()
            .unwrap()
            .parent;
        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();

        db.scoped(1).link_child(parent.id, own.id).await.unwrap();
        db.scoped(1).link_child(parent.id, own.id).await.unwrap();
        let err = db
            .scoped(1)
            .link_child(parent.id, foreign.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");
        let err = db
            .scoped(2)
            .link_child(parent.id, foreign.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");
        let links: Vec<(i64, i64, Option<i64>)> =
            sqlx::query_as("SELECT parent_id, student_id, owner_id FROM parent_students")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(links, [(parent.id, own.id, Some(1))]);

        // Отвязка чужого кабинета не трогает пару первого.
        db.scoped(2).unlink_child(parent.id, own.id).await.unwrap();
        db.scoped(1).unlink_child(parent.id, own.id).await.unwrap();
        let links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM parent_students")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(links, 0);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Участник группы не пересекает кабинет: своя пара принимается и
    /// повторяется, чужая группа или ученик отвергаются без вставки.
    #[tokio::test]
    async fn toggle_member_refuses_foreign_rows() {
        let (db, path) = test_db("people-members").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();

        let group = db.scoped(1).upsert_group("Python").await.unwrap();
        let foreign_group = db.scoped(2).upsert_group("Другие").await.unwrap();
        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();

        assert!(db.scoped(1).toggle_member(group.id, own.id).await.unwrap());
        assert!(!db.scoped(1).toggle_member(group.id, own.id).await.unwrap());
        assert!(db.scoped(1).toggle_member(group.id, own.id).await.unwrap());

        let err = db
            .scoped(1)
            .toggle_member(group.id, foreign.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");
        let err = db
            .scoped(1)
            .toggle_member(foreign_group.id, own.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");
        let links: Vec<(i64, i64, Option<i64>)> =
            sqlx::query_as("SELECT group_id, student_id, owner_id FROM group_members")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(links, [(group.id, own.id, Some(1))]);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Заметка о чужом ученике не пишется; о своём — пишется с владельцем кабинета.
    #[tokio::test]
    async fn add_student_comment_refuses_foreign_student() {
        let (db, path) = test_db("people-comments").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();

        let now = Utc::now().trunc_subsecs(0);
        let err = db
            .scoped(1)
            .add_student_comment(foreign.id, "Чужой", now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("вне кабинета"), "{err}");
        let comment = db
            .scoped(1)
            .add_student_comment(own.id, "Свой", now)
            .await
            .unwrap();
        assert_eq!(comment.student_id, own.id);
        let rows: Vec<(i64, Option<i64>)> =
            sqlx::query_as("SELECT student_id, owner_id FROM student_comments")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(rows, [(own.id, Some(1))]);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Чтения и правки учеников и родителей ограничены кабинетом: чужой id не
    /// виден и не меняется, а связки и списки детей строятся только из своих строк.
    #[tokio::test]
    async fn students_and_parents_are_scoped_to_owner() {
        let (db, path) = test_db("people-read-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();

        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        let own_parent = db
            .scoped(1)
            .create_web_parent("Ольга", "89990000001")
            .await
            .unwrap()
            .unwrap()
            .parent;
        let foreign_parent = db
            .scoped(2)
            .create_web_parent("Пётр", "89990000002")
            .await
            .unwrap()
            .unwrap()
            .parent;

        // Списки и чтения по id видят только свой кабинет.
        let student_ids = |list: Vec<Student>| list.into_iter().map(|s| s.id).collect::<Vec<_>>();
        let parent_ids = |list: Vec<Parent>| list.into_iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(student_ids(db.scoped(1).active_students().await.unwrap()), [own.id]);
        assert_eq!(
            student_ids(db.scoped(2).active_students().await.unwrap()),
            [foreign.id]
        );
        assert_eq!(db.scoped(1).student_by_id(own.id).await.unwrap().map(|s| s.id), Some(own.id));
        assert!(db.scoped(1).student_by_id(foreign.id).await.unwrap().is_none());
        assert!(db.scoped(2).student_by_id(own.id).await.unwrap().is_none());
        assert_eq!(
            db.scoped(1).student_by_user_id(10).await.unwrap().map(|s| s.id),
            Some(own.id)
        );
        assert!(db.scoped(1).student_by_user_id(11).await.unwrap().is_none());
        assert!(db.scoped(2).student_by_user_id(10).await.unwrap().is_none());
        assert_eq!(
            parent_ids(db.scoped(1).active_parents().await.unwrap()),
            [own_parent.id]
        );
        assert_eq!(
            db.scoped(1).parent_by_id(own_parent.id).await.unwrap().map(|p| p.id),
            Some(own_parent.id)
        );
        assert!(db.scoped(1).parent_by_id(foreign_parent.id).await.unwrap().is_none());
        assert_eq!(
            db.scoped(1)
                .parent_by_user_id(own_parent.user_id)
                .await
                .unwrap()
                .map(|p| p.id),
            Some(own_parent.id)
        );
        assert!(
            db.scoped(1)
                .parent_by_user_id(foreign_parent.user_id)
                .await
                .unwrap()
                .is_none()
        );

        // Правки чужой строки не проходят и ничего не меняют.
        assert!(!db.scoped(1).update_student_note(foreign.id, Some("чужой")).await.unwrap());
        assert!(db.scoped(1).update_student_note(own.id, Some("свой")).await.unwrap());
        assert!(!db.scoped(1).deactivate_student(11).await.unwrap());
        assert!(db.scoped(2).deactivate_student(11).await.unwrap());

        // Связка и списки детей — в своём кабинете.
        db.scoped(1).link_child(own_parent.id, own.id).await.unwrap();
        let err = db
            .scoped(1)
            .link_child(own_parent.id, foreign.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");
        assert_eq!(
            student_ids(db.scoped(1).children_of_parent(own_parent.id).await.unwrap()),
            [own.id]
        );
        assert!(
            db.scoped(2)
                .children_of_parent(own_parent.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.scoped(1).parents_of_student(own.id).await.unwrap(),
            [own_parent.user_id]
        );
        assert!(db.scoped(2).parents_of_student(own.id).await.unwrap().is_empty());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// `/users` показывает только людей этого кабинета: общий человек виден в
    /// каждом своём кабинете один раз, чужой не виден, а база с несколькими
    /// кабинетами без явного владельца отказывает вместо угадывания.
    #[tokio::test]
    async fn people_lists_only_the_workspaces_members() {
        let (db, path) = test_db("people-list").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, Some("ivan"), "Иван"))
            .await
            .unwrap();
        db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        db.scoped(2).add_student(10, "Иван", None).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        db.upsert_user(&user(12, None, "Без")).await.unwrap();
        db.scoped(1)
            .create_web_parent("Ольга", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        db.scoped(2)
            .create_web_parent("Нина", "+7 (999) 123-45-68")
            .await
            .unwrap()
            .unwrap();

        let names = |people: Vec<User>| people.into_iter().map(|u| u.name).collect::<Vec<_>>();
        let first = db.scoped(1).people().await.unwrap();
        assert_eq!(names(first.clone()), ["Иван", "Ольга"]);
        assert_eq!(first[0].username, Some("ivan".to_string()));
        assert_eq!(
            names(db.scoped(2).people().await.unwrap()),
            ["Иван", "Нина", "Пётр"]
        );
        assert_eq!(first.iter().filter(|u| u.id == 10).count(), 1);

        let err = db.people().await.unwrap_err();
        assert!(err.to_string().contains("несколько кабинетов"), "{err}");
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Группы, участники и получатели урока ограничены кабинетом: чужой id не
    /// виден, не меняется и не приносит чужих учеников в урок.
    #[tokio::test]
    async fn groups_and_members_are_scoped_to_owner() {
        let (db, path) = test_db("people-group-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();

        let own_group = db.scoped(1).upsert_group("Python").await.unwrap();
        let foreign_group = db.scoped(2).upsert_group("Python").await.unwrap();
        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();

        let group_ids = |list: Vec<Group>| list.into_iter().map(|g| g.id).collect::<Vec<_>>();
        assert_eq!(group_ids(db.scoped(1).groups().await.unwrap()), [own_group.id]);
        assert_eq!(group_ids(db.scoped(2).groups().await.unwrap()), [foreign_group.id]);
        assert!(db.scoped(1).group_by_id(foreign_group.id).await.unwrap().is_none());
        assert!(db.scoped(2).group_by_id(own_group.id).await.unwrap().is_none());
        assert!(!db.scoped(1).set_group_lesson_minutes(foreign_group.id, Some(45)).await.unwrap());
        assert!(db.scoped(2).set_group_lesson_minutes(foreign_group.id, Some(45)).await.unwrap());
        assert_eq!(
            db.scoped(2).group_by_id(foreign_group.id).await.unwrap().unwrap().lesson_minutes,
            Some(45)
        );

        assert!(db.scoped(1).toggle_member(own_group.id, own.id).await.unwrap());
        assert_eq!(db.scoped(1).group_member_ids(own_group.id).await.unwrap(), [own.id]);
        assert!(db.scoped(2).group_member_ids(own_group.id).await.unwrap().is_empty());
        let err = db
            .scoped(1)
            .toggle_member(foreign_group.id, own.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");
        let err = db
            .scoped(1)
            .toggle_member(own_group.id, foreign.id)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("связка вне кабинета"), "{err}");

        let Booking::Added(lessons) = db
            .scoped(1)
            .add_lessons(Who::Student(own.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        assert_eq!(
            db.scoped(1).lesson_recipients(lessons[0].id).await.unwrap(),
            [own.user_id]
        );
        assert!(
            db.scoped(2)
                .lesson_recipients(lessons[0].id)
                .await
                .unwrap()
                .is_empty()
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Заметки и ссылки на трансляцию читаются и меняются только в своём кабинете.
    #[tokio::test]
    async fn comments_and_stream_url_are_scoped_to_owner() {
        let (db, path) = test_db("people-comment-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();

        let own = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        let own_group = db.scoped(1).upsert_group("Python").await.unwrap();
        let foreign_group = db.scoped(2).upsert_group("Python").await.unwrap();
        let now = Utc::now().trunc_subsecs(0);

        let comment = db.scoped(1).add_student_comment(own.id, "Свой", now).await.unwrap();
        let err = db
            .scoped(1)
            .add_student_comment(foreign.id, "Чужой", now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("вне кабинета"), "{err}");
        assert_eq!(
            db.scoped(1).student_comments(own.id).await.unwrap().iter().map(|c| c.id).collect::<Vec<_>>(),
            [comment.id]
        );
        assert!(db.scoped(2).student_comments(own.id).await.unwrap().is_empty());
        assert!(!db.scoped(2).delete_student_comment(comment.id).await.unwrap());
        assert!(db.scoped(1).delete_student_comment(comment.id).await.unwrap());
        assert!(db.scoped(1).student_comments(own.id).await.unwrap().is_empty());

        let own_url = "https://example.com/own";
        let foreign_url = "https://example.com/foreign";
        assert!(db.scoped(1).set_stream_url(Who::Student(own.id), Some(own_url)).await.unwrap());
        assert!(!db.scoped(2).set_stream_url(Who::Student(own.id), Some(foreign_url)).await.unwrap());
        assert_eq!(db.scoped(1).stream_url(Who::Student(own.id)).await.unwrap(), Some(own_url.to_string()));
        assert!(db.scoped(2).stream_url(Who::Student(own.id)).await.unwrap().is_none());
        assert!(db.scoped(1).set_stream_url(Who::Group(own_group.id), Some(own_url)).await.unwrap());
        assert!(!db.scoped(2).set_stream_url(Who::Group(own_group.id), Some(foreign_url)).await.unwrap());
        assert_eq!(db.scoped(1).stream_url(Who::Group(own_group.id)).await.unwrap(), Some(own_url.to_string()));
        assert!(db.scoped(2).stream_url(Who::Group(own_group.id)).await.unwrap().is_none());
        assert!(db.scoped(2).stream_url(Who::Group(foreign_group.id)).await.unwrap().is_none());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Без явного кабинета несколько кабинетов не угадываются: чтения и записи
    /// людей отказывают, а scoped-дескриптор работает.
    #[tokio::test]
    async fn people_owner_refuses_ambiguous_scope() {
        let (db, path) = test_db("people-owner-ambiguous").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;

        let err = db.active_students().await.unwrap_err();
        assert!(err.to_string().contains("несколько кабинетов"), "{err}");
        let err = db.add_student(10, "Иван", None).await.unwrap_err();
        assert!(err.to_string().contains("несколько кабинетов"), "{err}");
        assert!(db.scoped(1).active_students().await.unwrap().is_empty());

        // Один активный и один приостановленный — тот же отказ.
        db.exec_test_sql("UPDATE tutors SET status = 'suspended' WHERE id = 2")
            .await
            .unwrap();
        let err = db.active_students().await.unwrap_err();
        assert!(err.to_string().contains("несколько кабинетов"), "{err}");
        assert!(db.scoped(1).active_students().await.unwrap().is_empty());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Глобальное чтение привязки Telegram: активная строка важнее неактивной,
    /// владелец едет вместе со строкой, а отсутствие строк — `None`.
    #[tokio::test]
    async fn identity_records_prefers_active_and_keeps_owner() {
        let (db, path) = test_db("identity-records").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;

        seed_student_row(&db, 10, Some(1), false).await;
        seed_student_row(&db, 10, Some(2), true).await;
        let records = db.identity_records(10).await.unwrap();
        assert!(records.student.as_ref().unwrap().active);
        assert_eq!(records.owner, Some(2));
        assert!(records.parent.is_none());

        seed_parent_row(&db, 11, Some(2), true).await;
        let records = db.identity_records(11).await.unwrap();
        assert_eq!(records.parent.as_ref().unwrap().user_id, 11);
        assert_eq!(records.owner, Some(2));

        let records = db.identity_records(12).await.unwrap();
        assert!(records.student.is_none() && records.parent.is_none());
        assert_eq!(records.owner, None);

        seed_student_row(&db, 13, Some(1), true).await;
        seed_parent_row(&db, 13, Some(2), true).await;
        let records = db.identity_records(13).await.unwrap();
        assert!(records.student.is_some() && records.parent.is_some());
        assert_eq!(records.owner, Some(1));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invites_accept_once_and_expire() {
        use chrono::{TimeDelta, TimeZone};

        let path = std::env::temp_dir().join(format!("bot-test-invites-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, Some("masha"), "Мария С."))
            .await
            .unwrap();
        db.upsert_user(&user(2, None, "Пётр")).await.unwrap();

        let now = Utc.with_ymd_and_hms(2026, 10, 23, 12, 0, 0).unwrap();
        let week = now + TimeDelta::days(7);
        db.create_invite("tokenA", "Маша", Some("9 класс"), InviteKind::Student, now, week)
            .await
            .unwrap();
        db.create_invite("tokenB", "Пётр", None, InviteKind::Student, now, now + TimeDelta::hours(1))
            .await
            .unwrap();
        // Токен уникален.
        assert!(
            db.create_invite("tokenA", "Другой", None, InviteKind::Student, now, week)
                .await
                .is_err()
        );

        assert_eq!(
            db.accept_invite("nope", 1, now).await.unwrap().unwrap_err(),
            InviteError::NotFound
        );

        // Имя и заметка берутся из приглашения, а не из Telegram.
        let masha = db.accept_invite("tokenA", 1, now).await.unwrap().unwrap().value;
        assert_eq!(masha.name, "Маша");
        assert_eq!(masha.note.as_deref(), Some("9 класс"));
        assert!(masha.active);

        // Вторым по той же ссылке нельзя, и ученика не появляется.
        assert_eq!(
            db.accept_invite("tokenA", 2, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Used
        );
        assert!(db.student_by_user_id(2).await.unwrap().is_none());

        // Просроченное не принимается и остаётся неиспользованным.
        let late = now + TimeDelta::hours(1);
        assert_eq!(
            db.accept_invite("tokenB", 2, late)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Expired
        );
        assert!(db.student_by_user_id(2).await.unwrap().is_none());
        let used_by: Option<i64> =
            sqlx::query_scalar("SELECT used_by FROM invites WHERE token = 'tokenB'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(used_by, None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invite_scope_uses_row_owner() {
        let (db, path) = test_db("invite-scope").await;
        db.bootstrap_owner(1).await.unwrap();
        seed_tutor(&db, 9, "Второй", "active").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(7);

        // Строку приглашения читает токен, а не дескриптор: владелец — 9.
        db.scoped(1)
            .create_invite("owned", "Маша", None, InviteKind::Student, now, expires)
            .await
            .unwrap();
        sqlx::query("UPDATE invites SET owner_id = 9 WHERE token = 'owned'")
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(
            db.invite_scope("owned").await.unwrap(),
            Some((InviteKind::Student, 9, None))
        );

        // Приостановленный кабинет не обслуживается: приглашение как не найденное.
        seed_tutor(&db, 8, "Третий", "suspended").await;
        db.scoped(1)
            .create_invite("suspended", "Пётр", None, InviteKind::Parent, now, expires)
            .await
            .unwrap();
        sqlx::query("UPDATE invites SET owner_id = 8 WHERE token = 'suspended'")
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(db.invite_scope("suspended").await.unwrap(), None);
        assert_eq!(db.invite_scope("nope").await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invite_scope_legacy_null_uses_sole_tutor() {
        let (db, path) = test_db("invite-scope-legacy").await;
        db.bootstrap_owner(1).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        // Безвладельную строку пишем напрямую: scoped `create_invite` записал бы
        // владельца и уничтожил смысл проверки.
        sqlx::query(
            "INSERT INTO invites (token, name, kind, created_at, expires_at)
             VALUES ('legacy', 'Маша', 'student', ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(7))
        .execute(&db.pool)
        .await
        .unwrap();

        // Единственный кабинет и он активен: старую строку обслуживаем.
        assert_eq!(
            db.invite_scope("legacy").await.unwrap(),
            Some((InviteKind::Student, 1, None))
        );

        // Второй кабинет, приостановленный: активный уже не единственный.
        seed_tutor(&db, 9, "Второй", "suspended").await;
        assert_eq!(db.invite_scope("legacy").await.unwrap(), None);
        // И второй активный: NULL-владелец между кабинетами не угадывается.
        sqlx::query("UPDATE tutors SET status = 'active' WHERE id = 9")
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(db.invite_scope("legacy").await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn create_invite_binds_the_calling_tutor() {
        let (db, path) = test_db("invite-owner").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let now = Utc::now().trunc_subsecs(0);

        db.scoped(2)
            .create_invite(
                "owned",
                "Маша",
                None,
                InviteKind::Student,
                now,
                now + TimeDelta::days(7),
            )
            .await
            .unwrap();
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM invites WHERE token = 'owned'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(2));
        assert_eq!(
            db.invite_scope("owned").await.unwrap(),
            Some((InviteKind::Student, 2, None))
        );

        // Выписанный кабинет принимает ссылку, чужой — как не найденную.
        assert!(matches!(
            db.scoped(1).accept_invite("owned", 42, now).await.unwrap(),
            Err(InviteError::NotFound)
        ));

        // Токен остаётся глобально уникальным: вторая строка — ошибка.
        let dup = sqlx::query(
            "INSERT INTO invites (token, name, kind, created_at, expires_at)
             VALUES ('owned', 'Пётр', 'student', ?, ?)",
        )
        .bind(now)
        .bind(now + TimeDelta::days(7))
        .execute(&db.pool)
        .await
        .unwrap_err()
        .to_string();
        assert!(dup.contains("UNIQUE constraint failed: invites.token"), "{dup}");

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn migration_settings_keys_are_per_tutor() {
        let (db, path) = test_db("settings-keys").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let day = "2026-12-03";

        let settings_sql =
            "INSERT INTO app_settings (owner_id, timezone, work_start, work_end,
                 step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
                 homework_reminder_hours)
             VALUES (?, 'UTC', '09:00', '21:00', 60, 60, '5', '1', '3')";
        for owner in [1_i64, 2] {
            sqlx::query(settings_sql)
                .bind(owner)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let dup = sqlx::query(settings_sql)
            .bind(1_i64)
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(dup.contains("UNIQUE constraint failed: app_settings.owner_id"), "{dup}");

        // Одна безвладельная строка — режим без кабинетов; вторая запрещена.
        sqlx::query(settings_sql)
            .bind(None::<i64>)
            .execute(&db.pool)
            .await
            .unwrap();
        let legacy = sqlx::query(settings_sql)
            .bind(None::<i64>)
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            legacy.contains("UNIQUE constraint failed: index 'app_settings_legacy_single'"),
            "{legacy}"
        );

        // Отметки: (кабинет, день) и (кабинет, выпуск) — ключи каждого кабинета.
        for owner in [1_i64, 2] {
            sqlx::query("INSERT INTO digests_sent (owner_id, day) VALUES (?, ?)")
                .bind(owner)
                .bind(day)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let dup = sqlx::query("INSERT INTO digests_sent (owner_id, day) VALUES (1, ?)")
            .bind(day)
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            dup.contains("UNIQUE constraint failed: digests_sent.owner_id, digests_sent.day"),
            "{dup}"
        );
        sqlx::query("INSERT INTO digests_sent (owner_id, day) VALUES (NULL, ?)")
            .bind(day)
            .execute(&db.pool)
            .await
            .unwrap();
        let legacy = sqlx::query("INSERT INTO digests_sent (owner_id, day) VALUES (NULL, ?)")
            .bind(day)
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(legacy.contains("UNIQUE constraint failed: digests_sent.day"), "{legacy}");

        for owner in [1_i64, 2] {
            sqlx::query("INSERT INTO releases_sent (owner_id, id) VALUES (?, '2026-10-28')")
                .bind(owner)
                .execute(&db.pool)
                .await
                .unwrap();
        }
        let dup = sqlx::query("INSERT INTO releases_sent (owner_id, id) VALUES (1, '2026-10-28')")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            dup.contains("UNIQUE constraint failed: releases_sent.owner_id, releases_sent.id"),
            "{dup}"
        );
        sqlx::query("INSERT INTO releases_sent (owner_id, id) VALUES (NULL, '2026-10-28')")
            .execute(&db.pool)
            .await
            .unwrap();
        let legacy =
            sqlx::query("INSERT INTO releases_sent (owner_id, id) VALUES (NULL, '2026-10-28')")
                .execute(&db.pool)
                .await
                .unwrap_err()
                .to_string();
        assert!(legacy.contains("UNIQUE constraint failed: releases_sent.id"), "{legacy}");

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn settings_migration_rolls_back_to_old_keys() {
        let path = std::env::temp_dir().join(format!(
            "bot-test-settings-rollback-{}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());
        let pool = SqlitePoolOptions::new()
            .connect_with(
                SqliteConnectOptions::from_str(&url)
                    .unwrap()
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        // Схема прямо перед пересборкой настроек и книг отправок.
        sqlx::migrate!("./migrations")
            .run_to(20261210000005, &pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO app_settings (id, digest_time, timezone, work_start, work_end,
                 step_minutes, lesson_minutes, reminder_minutes, payment_reminder_days,
                 homework_reminder_hours)
             VALUES (1, '21:00', 'Europe/Moscow', '09:00', '21:00', 60, 60, '5', '1', '3')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO digests_sent (day) VALUES ('2026-12-03')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO releases_sent (id) VALUES ('2026-10-28')")
            .execute(&pool)
            .await
            .unwrap();

        // DDL в SQLite транзакционен: откат возвращает старые ключи и строки.
        let mut tx = pool.begin().await.unwrap();
        sqlx::raw_sql(include_str!(
            "../migrations/20261210000006_settings_invites_per_tutor.sql"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.rollback().await.unwrap();

        let normalize = |ddl: &str| ddl.split_whitespace().collect::<Vec<_>>().join(" ");
        for (table, needle) in [
            ("app_settings", "CHECK (id = 1)"),
            ("digests_sent", "day TEXT PRIMARY KEY NOT NULL"),
            ("releases_sent", "id TEXT PRIMARY KEY NOT NULL"),
        ] {
            let ddl: String = sqlx::query_scalar(
                "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?",
            )
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert!(normalize(&ddl).contains(needle), "{table}: {needle}: {ddl}");
        }
        let settings: (i64, String) =
            sqlx::query_as("SELECT id, timezone FROM app_settings")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(settings, (1, "Europe/Moscow".to_string()));
        let day: String = sqlx::query_scalar("SELECT day FROM digests_sent")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(day, "2026-12-03");
        let release: String = sqlx::query_scalar("SELECT id FROM releases_sent")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(release, "2026-10-28");

        pool.close().await;
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn invites_retry_by_same_user_reactivates() {
        let (db, path) = test_db("invite-retry").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        db.upsert_user(&user(43, None, "Пётр")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(7);
        db.create_invite("retry", "Маша", None, InviteKind::Student, now, expires)
            .await
            .unwrap();

        let first = db.accept_invite("retry", 42, now).await.unwrap().unwrap();
        assert!(!first.replay);
        assert!(first.value.active);
        // Убранный ученик возвращается по той же ссылке с тем же id.
        db.deactivate_student(42).await.unwrap();
        let again = db.accept_invite("retry", 42, now).await.unwrap().unwrap();
        assert!(again.replay);
        assert_eq!(again.value.id, first.value.id);
        assert!(again.value.active);

        // Другому — по-прежнему «использовано», строки не появляется.
        assert_eq!(
            db.accept_invite("retry", 43, now).await.unwrap().unwrap_err(),
            InviteError::Used
        );
        assert!(db.student_by_user_id(43).await.unwrap().is_none());
        // Просроченную не принимает и тот, кто её принял.
        assert_eq!(
            db.accept_invite("retry", 42, expires).await.unwrap().unwrap_err(),
            InviteError::Expired
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Чужое использование и срок ссылки важнее членства: активный участник по
    /// чужой использованной или просроченной ссылке получает `Used`/`Expired`,
    /// а не «уже в списке». Свежая чужая ссылка по-прежнему не тратится.
    #[tokio::test]
    async fn invite_refusal_prefers_link_state_over_membership() {
        let (db, path) = test_db("invite-link-state").await;
        db.bootstrap_owner(1).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(7);
        let past = now - TimeDelta::days(8);
        let expired = past + TimeDelta::days(7);

        // Активный ученик 42 и активный родитель 43.
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        db.add_student(42, "Маша", None).await.unwrap();
        db.upsert_user(&user(43, None, "Ольга")).await.unwrap();
        db.create_invite("parent-own", "Ольга", None, InviteKind::Parent, now, expires)
            .await
            .unwrap();
        db.accept_parent_invite("parent-own", 43, now)
            .await
            .unwrap()
            .unwrap();

        // Родительская ссылка, занятая другим, для активного ученика — `Used`.
        db.upsert_user(&user(44, None, "Пётр")).await.unwrap();
        db.create_invite("parent-used", "Пётр", None, InviteKind::Parent, now, expires)
            .await
            .unwrap();
        db.accept_parent_invite("parent-used", 44, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.accept_parent_invite("parent-used", 42, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Used
        );

        // Просроченная родительская ссылка для него же — `Expired`.
        db.create_invite("parent-old", "Пётр", None, InviteKind::Parent, past, expired)
            .await
            .unwrap();
        assert_eq!(
            db.accept_parent_invite("parent-old", 42, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Expired
        );

        // Свежая родительская ссылка: активному ученику отказ, ссылка цела.
        db.create_invite("parent-fresh", "Пётр", None, InviteKind::Parent, now, expires)
            .await
            .unwrap();
        assert_eq!(
            db.accept_parent_invite("parent-fresh", 42, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::AlreadyStudent
        );
        assert_eq!(
            db.invite_scope("parent-fresh").await.unwrap().unwrap().2,
            None
        );

        // Зеркально: ученическая ссылка, занятая другим, для активного родителя.
        db.upsert_user(&user(45, None, "Иван")).await.unwrap();
        db.create_invite("student-used", "Иван", None, InviteKind::Student, now, expires)
            .await
            .unwrap();
        db.accept_invite("student-used", 45, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.accept_invite("student-used", 43, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Used
        );
        db.create_invite("student-old", "Иван", None, InviteKind::Student, past, expired)
            .await
            .unwrap();
        assert_eq!(
            db.accept_invite("student-old", 43, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Expired
        );
        db.create_invite("student-fresh", "Иван", None, InviteKind::Student, now, expires)
            .await
            .unwrap();
        assert_eq!(
            db.accept_invite("student-fresh", 43, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::AlreadyParent
        );
        assert_eq!(
            db.invite_scope("student-fresh").await.unwrap().unwrap().2,
            None
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scoped_accept_selects_tutor_in_accept_transaction() {
        let (db, path) = test_db("invite-scoped-accept").await;
        db.bootstrap_owner(1).await.unwrap();
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        db.create_invite("scoped", "Маша", None, InviteKind::Student, now, now + TimeDelta::days(7))
            .await
            .unwrap();

        // Ручка кабинета пишет членство и выбор кабинета одной транзакцией.
        let student = db
            .scoped(1)
            .accept_invite("scoped", 42, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        assert!(student.active);
        assert_eq!(db.user_role(42).await.unwrap().unwrap().active_tutor_id, Some(1));

        // Отказ роли откатывает и членство, и выбор: приглашение не потрачено.
        db.upsert_user(&user(43, None, "Пётр")).await.unwrap();
        db.create_invite("parent", "Пётр", None, InviteKind::Parent, now, now + TimeDelta::days(7))
            .await
            .unwrap();
        db.accept_parent_invite("parent", 43, now)
            .await
            .unwrap()
            .unwrap();
        // Без кабинета принимает единственный активный репетитор: он же и
        // записан в `users.active_tutor_id` этой же транзакцией.
        assert_eq!(db.user_role(43).await.unwrap().unwrap().active_tutor_id, Some(1));
        // Роль в `users` остаётся родительской: отказ теперь даёт `ensure_role`,
        // а не проверка активного членства (её запись убрана).
        db.deactivate_parent(43).await.unwrap();
        db.create_invite("student", "Пётр", None, InviteKind::Student, now, now + TimeDelta::days(7))
            .await
            .unwrap();
        let err = db
            .scoped(1)
            .accept_invite("student", 43, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("role_conflict"), "{err}");
        // Отказ откатил только собственную транзакцию: прежний выбор кабинета
        // родительского принятия остался.
        assert_eq!(db.user_role(43).await.unwrap().unwrap().active_tutor_id, Some(1));
        assert_eq!(db.invite_scope("student").await.unwrap().unwrap().2, None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Кабинет принятия — сохранённый `invites.owner_id` из той же транзакции, а
    /// не дескриптор вызывающего. Чужой scoped-дескриптор отказывает, общий
    /// принимает в сохранённый кабинет, прежняя NULL-строка без владельца при
    /// двух кабинетах не угадывается, а приостановленный владелец не обслуживается.
    #[tokio::test]
    async fn invite_accept_reads_stored_owner_in_transaction() {
        let (db, path) = test_db("invite-stored-owner").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(7);
        for (token, kind) in [("second", "student"), ("parent", "parent")] {
            db.exec_test_sql(&format!(
                "INSERT INTO invites (token, name, kind, created_at, expires_at, owner_id)
                 VALUES ('{token}', 'Маша', '{kind}', '{}', '{}', 2)",
                now.to_rfc3339(),
                expires.to_rfc3339()
            ))
            .await
            .unwrap();
        }
        db.upsert_user(&user(42, None, "Маша")).await.unwrap();
        db.upsert_user(&user(43, None, "Ольга")).await.unwrap();

        // Чужой кабинет не принимает приглашение, даже зная токен.
        assert_eq!(
            db.scoped(1)
                .accept_invite("second", 42, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );
        assert_eq!(
            db.scoped(1)
                .accept_parent_invite("parent", 43, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );
        assert!(db.scoped(1).student_by_user_id(42).await.unwrap().is_none());
        assert!(db.scoped(1).parent_by_user_id(43).await.unwrap().is_none());

        // Общий дескриптор берёт сохранённого владельца: членство и выбор — 2.
        let student = db
            .accept_invite("second", 42, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        let student_owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM students WHERE id = ?")
                .bind(student.id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(student_owner, Some(2));
        let parent = db
            .accept_parent_invite("parent", 43, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        let parent_owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM parents WHERE id = ?")
                .bind(parent.id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(parent_owner, Some(2));
        assert_eq!(db.user_role(42).await.unwrap().unwrap().active_tutor_id, Some(2));
        assert_eq!(db.user_role(43).await.unwrap().unwrap().active_tutor_id, Some(2));

        // Прежняя NULL-строка при двух кабинетах не угадывается.
        db.exec_test_sql(&format!(
            "INSERT INTO invites (token, name, kind, created_at, expires_at, owner_id)
             VALUES ('legacy', 'Пётр', 'student', '{}', '{}', NULL)",
            now.to_rfc3339(),
            expires.to_rfc3339()
        ))
        .await
        .unwrap();
        db.upsert_user(&user(44, None, "Пётр")).await.unwrap();
        assert_eq!(
            db.accept_invite("legacy", 44, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );

        // Приостановленный сохранённый владелец не обслуживается: даже занятая
        // ссылка отвечает «не найдено», а не состоянием ссылки.
        sqlx::query("UPDATE tutors SET status = 'suspended' WHERE id = 2")
            .execute(&db.pool)
            .await
            .unwrap();
        db.upsert_user(&user(45, None, "Иван")).await.unwrap();
        assert_eq!(
            db.accept_invite("second", 45, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn material_drafts_are_per_tutor() {
        let (db, path) = test_db("drafts-per-tutor").await;
        seed_tutor(&db, 1, "Иван", "active").await;
        seed_tutor(&db, 2, "Пётр", "active").await;
        db.upsert_user(&user(10, None, "Ученик")).await.unwrap();
        db.upsert_user(&user(11, None, "Второй")).await.unwrap();
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE owner_id = 1")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE owner_id = 2")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let future = now + TimeDelta::minutes(30);
        for (id, student, owner) in [(1, s1, 1), (2, s2, 2)] {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, starts_at, ends_at, owner_id)
                 VALUES (?, ?, ?, ?, ?)",
            )
            .bind(id)
            .bind(student)
            .bind(now)
            .bind(now + TimeDelta::hours(1))
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        let (l1, l2) = (1, 2);

        // Один и тот же Telegram-пользователь держит черновик в каждом кабинете.
        db.scoped(1)
            .start_draft(10, l1, DraftKind::Materials, future)
            .await
            .unwrap();
        db.scoped(2)
            .start_draft(10, l2, DraftKind::Materials, future)
            .await
            .unwrap();
        assert_eq!(
            db.scoped(1).draft(10, now).await.unwrap(),
            Some((l1, DraftKind::Materials))
        );
        assert_eq!(
            db.scoped(2).draft(10, now).await.unwrap(),
            Some((l2, DraftKind::Materials))
        );
        let ids: Vec<i64> =
            sqlx::query_scalar("SELECT id FROM material_drafts WHERE user_id = 10 ORDER BY owner_id")
                .fetch_all(&db.pool)
                .await
                .unwrap();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);

        // Чужой урок не создаёт черновик и не переносит свой.
        let err = db
            .scoped(1)
            .start_draft(10, l2, DraftKind::Materials, future)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("черновик вне кабинета"), "{err}");

        // Черновик потребляется только в своём кабинете: чужой вызов не пишет
        // задание и не удаляет черновик.
        db.scoped(2)
            .start_draft(10, l2, DraftKind::Board, future)
            .await
            .unwrap();
        assert!(
            !db.scoped(1)
                .add_homework_from_draft(10, l2, DraftKind::Board, "Доска", now)
                .await
                .unwrap()
        );
        assert_eq!(
            db.scoped(2).draft(10, now).await.unwrap(),
            Some((l2, DraftKind::Board))
        );
        assert!(
            db.scoped(2)
                .add_homework_from_draft(10, l2, DraftKind::Board, "Доска", now)
                .await
                .unwrap()
        );
        assert_eq!(db.scoped(2).draft(10, now).await.unwrap(), None);
        let board_owner: Option<i64> = sqlx::query_scalar(
            "SELECT owner_id FROM homework WHERE lesson_id = ? AND kind = 'board'",
        )
        .bind(l2)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(board_owner, Some(2));
        assert_eq!(
            db.scoped(1).draft(10, now).await.unwrap(),
            Some((l1, DraftKind::Materials))
        );

        // Ключ кабинета не даёт второй строки тому же пользователю.
        let duplicate = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at, owner_id)
             VALUES (10, ?, 'materials', ?, 1)",
        )
        .bind(l1)
        .bind(future)
        .execute(&db.pool)
        .await;
        assert!(duplicate.is_err());

        // База без кабинетов по-прежнему держит один черновик на пользователя.
        sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (11, ?, 'materials', ?)",
        )
        .bind(l1)
        .bind(future)
        .execute(&db.pool)
        .await
        .unwrap();
        let legacy_duplicate = sqlx::query(
            "INSERT INTO material_drafts (user_id, lesson_id, kind, expires_at)
             VALUES (11, ?, 'materials', ?)",
        )
        .bind(l1)
        .bind(future)
        .execute(&db.pool)
        .await;
        assert!(legacy_duplicate.is_err());

        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn materials_are_sent_once_and_drafts_expire() {
        use chrono::{TimeDelta, TimeZone};

        let path =
            std::env::temp_dir().join(format!("bot-test-materials-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (first, second) = (lessons[0].id, lessons[1].id);
        let now = Utc.with_ymd_and_hms(2026, 10, 23, 12, 0, 0).unwrap();

        // Черновик живёт до срока, новый заменяет прежний.
        db.start_draft(1, first, DraftKind::Materials, now + TimeDelta::minutes(30))
            .await
            .unwrap();
        assert_eq!(
            db.draft(1, now).await.unwrap(),
            Some((first, DraftKind::Materials))
        );
        assert_eq!(db.draft(2, now).await.unwrap(), None);
        assert_eq!(
            db.draft(1, now + TimeDelta::minutes(30)).await.unwrap(),
            None
        );
        db.start_draft(
            1,
            second,
            DraftKind::Materials,
            now + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        assert_eq!(
            db.draft(1, now).await.unwrap(),
            Some((second, DraftKind::Materials))
        );
        // Черновик ссылки заменяет черновик материалов.
        db.start_draft(1, first, DraftKind::Link, now + TimeDelta::minutes(30))
            .await
            .unwrap();
        assert_eq!(
            db.draft(1, now).await.unwrap(),
            Some((first, DraftKind::Link))
        );
        // Черновик длительности заменяет прежний и истекает так же.
        db.start_draft(1, second, DraftKind::Duration, now + TimeDelta::minutes(30))
            .await
            .unwrap();
        assert_eq!(
            db.draft(1, now).await.unwrap(),
            Some((second, DraftKind::Duration))
        );
        assert_eq!(
            db.draft(1, now + TimeDelta::minutes(30)).await.unwrap(),
            None
        );
        db.end_draft(1).await.unwrap();
        assert_eq!(db.draft(1, now).await.unwrap(), None);

        let count = db
            .add_material(
                first,
                MaterialKind::Text,
                None,
                None,
                Some("Повторить дроби"),
                now,
            )
            .await
            .unwrap();
        assert_eq!(count, 1);
        let count = db
            .add_material(
                first,
                MaterialKind::Document,
                Some("FILE"),
                None,
                Some("ДЗ"),
                now,
            )
            .await
            .unwrap();
        assert_eq!(count, 2);
        // Текст без файла и файл без file_id не сохраняются.
        assert!(
            db.add_material(first, MaterialKind::Photo, None, None, None, now)
                .await
                .is_err()
        );

        let unsent = db.unsent_materials(first).await.unwrap();
        assert_eq!(unsent.len(), 2);
        assert_eq!(unsent[1].kind, MaterialKind::Document);
        assert_eq!(unsent[1].file_id.as_deref(), Some("FILE"));
        assert!(db.unsent_materials(second).await.unwrap().is_empty());

        // Отправленные не уходят повторно, добавленные после — уходят.
        db.mark_materials_sent(first, unsent[1].id).await.unwrap();
        assert!(db.unsent_materials(first).await.unwrap().is_empty());
        db.add_material(first, MaterialKind::Text, None, None, Some("Ещё"), now)
            .await
            .unwrap();
        assert_eq!(db.unsent_materials(first).await.unwrap().len(), 1);
        assert_eq!(db.materials(first).await.unwrap().len(), 3);

        assert_eq!(db.clear_materials(first).await.unwrap(), 3);
        assert_eq!(db.material_count(first).await.unwrap(), 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_and_works_crud() {
        use chrono::{TimeDelta, TimeZone};

        let path =
            std::env::temp_dir().join(format!("bot-test-homework-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Пётр")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let petr = db.add_student(2, "Пётр", None).await.unwrap();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        // Задание: текст и документ, счётчик растёт с каждым добавлением.
        let count = db
            .add_homework(
                lesson_id,
                MaterialKind::Text,
                None,
                Some("Повторить дроби"),
                now,
            )
            .await
            .unwrap();
        assert_eq!(count, 1);
        let count = db
            .add_homework(
                lesson_id,
                MaterialKind::Document,
                Some("FILE"),
                Some("ДЗ"),
                now,
            )
            .await
            .unwrap();
        assert_eq!(count, 2);
        let homework = db.homework(lesson_id).await.unwrap();
        assert_eq!(homework.len(), 2);
        assert!(homework[0].id < homework[1].id);
        assert_eq!(homework[0].kind, MaterialKind::Text);
        assert_eq!(homework[0].text.as_deref(), Some("Повторить дроби"));
        assert_eq!(homework[1].kind, MaterialKind::Document);
        assert_eq!(homework[1].file_id.as_deref(), Some("FILE"));
        // Файл без file_id и текст с file_id не сохраняются.
        assert!(
            db.add_homework(lesson_id, MaterialKind::Photo, None, None, now)
                .await
                .is_err()
        );
        assert!(
            db.add_homework(lesson_id, MaterialKind::Text, Some("F"), Some("x"), now)
                .await
                .is_err()
        );
        assert_eq!(db.homework_count(lesson_id).await.unwrap(), 2);

        // Работы: у каждого ученика свой счётчик, у урока общий.
        assert_eq!(
            db.add_work(
                lesson_id,
                ivan.id,
                MaterialKind::Text,
                None,
                Some("Решение"),
                now
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(
            db.add_work(
                lesson_id,
                ivan.id,
                MaterialKind::Document,
                Some("WORK"),
                None,
                now
            )
            .await
            .unwrap(),
            2
        );
        assert_eq!(
            db.add_work(
                lesson_id,
                petr.id,
                MaterialKind::Photo,
                Some("PHOTO"),
                None,
                now
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(db.work_count(lesson_id).await.unwrap(), 3);
        assert_eq!(db.student_work_count(lesson_id, ivan.id).await.unwrap(), 2);
        assert_eq!(db.student_work_count(lesson_id, petr.id).await.unwrap(), 1);

        let ivan_works = db.student_works(lesson_id, ivan.id).await.unwrap();
        assert_eq!(ivan_works.len(), 2);
        assert!(ivan_works[0].id < ivan_works[1].id);
        assert_eq!(ivan_works[0].kind, MaterialKind::Text);
        assert_eq!(ivan_works[1].file_id.as_deref(), Some("WORK"));

        // Все работы: сначала по имени ученика, внутри ученика — по порядку добавления.
        let works = db.works(lesson_id).await.unwrap();
        let names: Vec<_> = works.iter().map(|w| w.student_name.as_str()).collect();
        assert_eq!(names, ["Иван", "Иван", "Пётр"]);
        assert!(works[0].id < works[1].id);
        assert_eq!(works[2].file_id.as_deref(), Some("PHOTO"));
        assert_eq!(
            Material::from(&works[0]),
            Material {
                id: works[0].id,
                kind: MaterialKind::Text,
                file_id: None,
                text: Some("Решение".to_string()),
                path: None,
                filename: None,
                mime: None,
                size: None,
            }
        );

        // Черновики задания и сдачи живут и стираются как черновики материалов.
        db.start_draft(
            1,
            lesson_id,
            DraftKind::Homework,
            now + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        assert_eq!(
            db.draft(1, now).await.unwrap(),
            Some((lesson_id, DraftKind::Homework))
        );
        db.start_draft(
            2,
            lesson_id,
            DraftKind::Submission,
            now + TimeDelta::minutes(30),
        )
        .await
        .unwrap();
        assert_eq!(
            db.draft(2, now).await.unwrap(),
            Some((lesson_id, DraftKind::Submission))
        );
        db.end_draft(1).await.unwrap();
        db.end_draft(2).await.unwrap();
        assert_eq!(db.draft(1, now).await.unwrap(), None);
        assert_eq!(db.draft(2, now).await.unwrap(), None);

        // Очистка задания не трогает работы.
        assert_eq!(db.clear_homework(lesson_id).await.unwrap(), 2);
        assert_eq!(db.homework_count(lesson_id).await.unwrap(), 0);
        assert!(db.homework(lesson_id).await.unwrap().is_empty());
        assert_eq!(db.work_count(lesson_id).await.unwrap(), 3);

        // Работа несуществующего ученика запрещена внешним ключом.
        assert!(
            db.add_work(lesson_id, 999, MaterialKind::Text, None, Some("x"), now)
                .await
                .is_err()
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn materials_files_and_works_are_scoped_to_owner() {
        let (db, path) = test_db("content-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1 = db.scoped(1).student_by_user_id(10).await.unwrap().unwrap().id;
        let s2 = db.scoped(2).student_by_user_id(11).await.unwrap().unwrap().id;
        let now = at(10, 11).start;
        let (l1, l2) = (100_i64, 200_i64);
        for (lesson, student, owner) in [(l1, s1, 1_i64), (l2, s2, 2_i64)] {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
                 VALUES (?, ?, ?, ?, 'active', ?)",
            )
            .bind(lesson)
            .bind(student)
            .bind(at(10, 11).start)
            .bind(at(10, 11).end)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        }

        // Свои вставки идут; чужой урок выглядит как отсутствующий.
        assert_eq!(
            db.scoped(1)
                .add_material(l1, MaterialKind::Text, None, None, Some("Свой"), now)
                .await
                .unwrap(),
            1
        );
        let err = db
            .scoped(2)
            .add_material(l1, MaterialKind::Text, None, None, Some("Чужой"), now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        assert_eq!(
            db.scoped(1)
                .add_homework(l1, MaterialKind::Text, None, Some("ДЗ"), now)
                .await
                .unwrap(),
            1
        );
        let err = db
            .scoped(2)
            .add_homework(l1, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        assert_eq!(
            db.scoped(1)
                .add_work(l1, s1, MaterialKind::Text, None, Some("Работа"), now)
                .await
                .unwrap(),
            1
        );
        // Чужой урок и чужой ученик работы отсекаются.
        for err in [
            db.scoped(2)
                .add_work(l1, s1, MaterialKind::Text, None, Some("Работа"), now)
                .await
                .unwrap_err()
                .to_string(),
            db.scoped(1)
                .add_work(l1, s2, MaterialKind::Text, None, Some("Работа"), now)
                .await
                .unwrap_err()
                .to_string(),
        ] {
            assert!(err.contains("вне кабинета"), "{err}");
        }

        // Содержимое второго кабинета.
        db.scoped(2)
            .add_material(l2, MaterialKind::Text, None, None, Some("Второй"), now)
            .await
            .unwrap();
        db.scoped(2)
            .add_homework(l2, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.scoped(2)
            .add_work(l2, s2, MaterialKind::Text, None, Some("Работа"), now)
            .await
            .unwrap();

        // Файлы на диске: свои строки у каждого кабинета, чужие не создаются.
        let m1_file = db
            .scoped(1)
            .add_material_file(l1, MaterialKind::Document, "one.pdf", "application/pdf", 10, "one.pdf", None, now)
            .await
            .unwrap();
        let h1_file = db
            .scoped(1)
            .add_homework_file(l1, MaterialKind::Document, "hw.pdf", "application/pdf", 11, "hw.pdf", None, now)
            .await
            .unwrap();
        let w1_file = db
            .scoped(1)
            .add_work_file(l1, s1, MaterialKind::Document, "work.pdf", "application/pdf", 12, "work.pdf", None, now)
            .await
            .unwrap();
        let m2_file = db
            .scoped(2)
            .add_material_file(l2, MaterialKind::Document, "two.pdf", "application/pdf", 13, "two.pdf", None, now)
            .await
            .unwrap();
        let h2_file = db
            .scoped(2)
            .add_homework_file(l2, MaterialKind::Document, "hw2.pdf", "application/pdf", 14, "hw2.pdf", None, now)
            .await
            .unwrap();
        let w2_file = db
            .scoped(2)
            .add_work_file(l2, s2, MaterialKind::Document, "work2.pdf", "application/pdf", 15, "work2.pdf", None, now)
            .await
            .unwrap();
        for err in [
            db.scoped(2)
                .add_material_file(l1, MaterialKind::Document, "x.pdf", "application/pdf", 1, "x.pdf", None, now)
                .await
                .unwrap_err()
                .to_string(),
            db.scoped(2)
                .add_homework_file(l1, MaterialKind::Document, "x.pdf", "application/pdf", 1, "x.pdf", None, now)
                .await
                .unwrap_err()
                .to_string(),
            db.scoped(2)
                .add_work_file(l1, s1, MaterialKind::Document, "x.pdf", "application/pdf", 1, "x.pdf", None, now)
                .await
                .unwrap_err()
                .to_string(),
            db.scoped(1)
                .add_work_file(l1, s2, MaterialKind::Document, "x.pdf", "application/pdf", 1, "x.pdf", None, now)
                .await
                .unwrap_err()
                .to_string(),
        ] {
            assert!(err.contains("вне кабинета"), "{err}");
        }

        // Чужие списки, счётчики и пути пусты, чужой файл не отдаётся.
        assert!(db.scoped(1).materials(l2).await.unwrap().is_empty());
        assert!(db.scoped(1).unsent_materials(l2).await.unwrap().is_empty());
        assert!(db.scoped(1).homework(l2).await.unwrap().is_empty());
        assert!(db.scoped(1).works(l2).await.unwrap().is_empty());
        assert!(db.scoped(1).student_works(l2, s2).await.unwrap().is_empty());
        assert!(db.scoped(1).student_work_details(l2, s2).await.unwrap().is_empty());
        assert_eq!(db.scoped(1).material_count(l2).await.unwrap(), 0);
        assert_eq!(db.scoped(1).homework_count(l2).await.unwrap(), 0);
        assert_eq!(db.scoped(1).board_homework_count(l2).await.unwrap(), 0);
        assert_eq!(db.scoped(1).work_count(l2).await.unwrap(), 0);
        assert_eq!(db.scoped(1).student_work_count(l2, s2).await.unwrap(), 0);
        assert!(db.scoped(1).material_paths(l2).await.unwrap().is_empty());
        assert!(db.scoped(1).homework_paths(l2).await.unwrap().is_empty());
        assert!(db.scoped(1).student_work_paths(l2, s2).await.unwrap().is_empty());
        assert!(db.scoped(1).material_file(m2_file).await.unwrap().is_none());
        assert!(db.scoped(1).homework_file(h2_file).await.unwrap().is_none());
        assert!(db.scoped(1).work_file(w2_file).await.unwrap().is_none());
        assert_eq!(db.scoped(1).material_file(m1_file).await.unwrap().unwrap().0, l1);
        assert_eq!(db.scoped(1).homework_file(h1_file).await.unwrap().unwrap().0, l1);
        assert_eq!(db.scoped(1).work_file(w1_file).await.unwrap().unwrap().0, s1);

        // Очистка чужого кабинета не удаляет его строки.
        assert_eq!(db.scoped(1).clear_materials(l2).await.unwrap(), 0);
        assert_eq!(db.scoped(1).clear_student_works(l2, s2).await.unwrap(), 0);
        assert_eq!(db.scoped(2).clear_materials(l2).await.unwrap(), 2);
        assert_eq!(db.scoped(2).clear_student_works(l2, s2).await.unwrap(), 2);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attachment_updates_refuse_foreign_rows() {
        let (db, path) = test_db("content-updates").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1 = db.scoped(1).student_by_user_id(10).await.unwrap().unwrap().id;
        let s2 = db.scoped(2).student_by_user_id(11).await.unwrap().unwrap().id;
        let now = at(10, 11).start;
        let (l1, l2) = (100_i64, 200_i64);
        for (lesson, student, owner) in [(l1, s1, 1_i64), (l2, s2, 2_i64)] {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
                 VALUES (?, ?, ?, ?, 'active', ?)",
            )
            .bind(lesson)
            .bind(student)
            .bind(at(10, 11).start)
            .bind(at(10, 11).end)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        }

        // Комментарий к чужой работе не пишется.
        db.scoped(2)
            .add_work(l2, s2, MaterialKind::Text, None, Some("Работа"), now)
            .await
            .unwrap();
        let work2 = db.scoped(2).student_works(l2, s2).await.unwrap()[0].id;
        assert!(!db.scoped(1).set_work_comment(work2, Some("чужой")).await.unwrap());
        assert!(db.scoped(2).set_work_comment(work2, Some("свой")).await.unwrap());
        assert_eq!(
            db.scoped(2).student_work_details(l2, s2).await.unwrap()[0]
                .comment
                .as_deref(),
            Some("свой")
        );

        // Замена чужого Telegram-файла не трогает строку.
        db.scoped(2)
            .add_material(l2, MaterialKind::Document, Some("FILE2"), Some(1), Some("Файл"), now)
            .await
            .unwrap();
        let material2 = db.scoped(2).materials(l2).await.unwrap()[0].id;
        let replacement = || ReplacementFile {
            kind: MaterialKind::Document,
            filename: "r.pdf",
            mime: "application/pdf",
            size: 5,
            path: "r.pdf",
            text: None,
        };
        assert!(!db
            .scoped(1)
            .replace_attachment(
                AttachmentSource::Materials,
                material2,
                "FILE2",
                replacement(),
            )
            .await
            .unwrap());
        assert!(db
            .scoped(2)
            .replace_attachment(
                AttachmentSource::Materials,
                material2,
                "FILE2",
                replacement(),
            )
            .await
            .unwrap());
        assert_eq!(
            db.scoped(2).material_file(material2).await.unwrap().unwrap().1.path.as_deref(),
            Some("r.pdf")
        );

        // Размер чужого «слишком большого» файла не меняется.
        db.scoped(2)
            .add_material(l2, MaterialKind::Document, Some("BIG2"), Some(1), Some("Большой"), now)
            .await
            .unwrap();
        let big = db
            .scoped(2)
            .materials(l2)
            .await
            .unwrap()
            .into_iter()
            .find(|m| m.file_id.as_deref() == Some("BIG2"))
            .unwrap();
        assert_eq!(big.size, Some(1));
        db.scoped(1)
            .mark_oversized_attachment(AttachmentSource::Materials, big.id, "BIG2", 999)
            .await
            .unwrap();
        let size = |materials: Vec<Material>| {
            materials
                .into_iter()
                .find(|m| m.id == big.id)
                .unwrap()
                .size
        };
        assert_eq!(size(db.scoped(2).materials(l2).await.unwrap()), Some(1));
        db.scoped(2)
            .mark_oversized_attachment(AttachmentSource::Materials, big.id, "BIG2", 42)
            .await
            .unwrap();
        assert_eq!(size(db.scoped(2).materials(l2).await.unwrap()), Some(42));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn disk_file_rows() {
        use chrono::TimeZone;

        let path =
            std::env::temp_dir().join(format!("bot-test-disk-files-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.upsert_user(&user(2, None, "Пётр")).await.unwrap();
        let ivan = db.add_student(1, "Иван", None).await.unwrap();
        let petr = db.add_student(2, "Пётр", None).await.unwrap();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        // Дисковые строки: file_id пуст, путь и метаданные заполнены.
        let mid = db
            .add_material_file(
                lesson_id,
                MaterialKind::Photo,
                "кот.png",
                "image/png",
                12,
                "diskname1",
                Some("подпись"),
                now,
            )
            .await
            .unwrap();
        let (lesson, m) = db.material_file(mid).await.unwrap().unwrap();
        assert_eq!(lesson, lesson_id);
        assert_eq!(m.id, mid);
        assert_eq!(m.kind, MaterialKind::Photo);
        assert_eq!(m.file_id, None);
        assert_eq!(m.path.as_deref(), Some("diskname1"));
        assert_eq!(m.filename.as_deref(), Some("кот.png"));
        assert_eq!(m.mime.as_deref(), Some("image/png"));
        assert_eq!(m.size, Some(12));
        assert_eq!(m.text.as_deref(), Some("подпись"));
        assert!(db.material_file(mid + 1000).await.unwrap().is_none());

        let hid = db
            .add_homework_file(
                lesson_id,
                MaterialKind::Document,
                "задание.pdf",
                "application/pdf",
                30,
                "diskname2",
                None,
                now,
            )
            .await
            .unwrap();
        let (lesson, h) = db.homework_file(hid).await.unwrap().unwrap();
        assert_eq!(lesson, lesson_id);
        assert_eq!(h.file_id, None);
        assert_eq!(h.path.as_deref(), Some("diskname2"));
        assert_eq!(h.filename.as_deref(), Some("задание.pdf"));
        assert_eq!(h.mime.as_deref(), Some("application/pdf"));
        assert_eq!(h.size, Some(30));
        assert_eq!(h.text, None);
        assert!(db.homework_file(hid + 1000).await.unwrap().is_none());

        let wid = db
            .add_work_file(
                lesson_id,
                ivan.id,
                MaterialKind::Photo,
                "решение.png",
                "image/png",
                8,
                "diskname3",
                Some("подпись"),
                now,
            )
            .await
            .unwrap();
        let (owner, w) = db.work_file(wid).await.unwrap().unwrap();
        assert_eq!(owner, ivan.id);
        assert_eq!(w.file_id, None);
        assert_eq!(w.path.as_deref(), Some("diskname3"));
        assert_eq!(w.filename.as_deref(), Some("решение.png"));
        assert_eq!(w.mime.as_deref(), Some("image/png"));
        assert_eq!(w.size, Some(8));
        assert!(db.work_file(wid + 1000).await.unwrap().is_none());

        // Списки отдают новые поля; Telegram-строки прежних add_* без пути.
        db.add_material(
            lesson_id,
            MaterialKind::Document,
            Some("FILE"),
            None,
            None,
            now,
        )
        .await
        .unwrap();
        db.add_homework(lesson_id, MaterialKind::Text, None, Some("Читать"), now)
            .await
            .unwrap();
        db.add_work(lesson_id, ivan.id, MaterialKind::Text, None, Some("Решение"), now)
            .await
            .unwrap();
        db.add_work(lesson_id, petr.id, MaterialKind::Photo, Some("PHOTO"), None, now)
            .await
            .unwrap();
        let materials = db.materials(lesson_id).await.unwrap();
        assert_eq!(materials[0].path.as_deref(), Some("diskname1"));
        assert_eq!(materials[1].file_id.as_deref(), Some("FILE"));
        assert_eq!(materials[1].path, None);
        let unsent = db.unsent_materials(lesson_id).await.unwrap();
        assert_eq!(unsent[0].path.as_deref(), Some("diskname1"));
        assert_eq!(unsent[1].path, None);
        let homework = db.homework(lesson_id).await.unwrap();
        assert_eq!(homework[0].path.as_deref(), Some("diskname2"));
        assert_eq!(homework[1].path, None);
        let works = db.works(lesson_id).await.unwrap();
        assert_eq!(works[0].path.as_deref(), Some("diskname3"));
        assert_eq!(works[1].path, None);
        assert_eq!(works[2].file_id.as_deref(), Some("PHOTO"));
        assert_eq!(works[2].path, None);
        let own = db.student_works(lesson_id, ivan.id).await.unwrap();
        assert_eq!(own[0].path.as_deref(), Some("diskname3"));
        assert_eq!(own[1].path, None);

        // CHECK: текст с путём, файл с file_id и путём, путь без filename.
        assert!(
            db.add_material_file(
                lesson_id,
                MaterialKind::Text,
                "x.txt",
                "text/plain",
                1,
                "diskname4",
                Some("текст"),
                now
            )
            .await
            .is_err()
        );
        assert!(
            sqlx::query(
                "INSERT INTO materials (lesson_id, kind, file_id, created_at, path, filename, mime, size)
                 VALUES (?, 'document', 'F', ?, 'p', 'f', 'image/png', 1)"
            )
            .bind(lesson_id)
            .bind(now)
            .execute(&db.pool)
            .await
            .is_err()
        );
        assert!(
            sqlx::query(
                "INSERT INTO materials (lesson_id, kind, created_at, path, filename, mime, size)
                 VALUES (?, 'document', ?, 'p', NULL, 'image/png', 1)"
            )
            .bind(lesson_id)
            .bind(now)
            .execute(&db.pool)
            .await
            .is_err()
        );

        // Сборщики путей видят только дисковые строки.
        assert_eq!(db.material_paths(lesson_id).await.unwrap(), ["diskname1"]);
        assert_eq!(db.homework_paths(lesson_id).await.unwrap(), ["diskname2"]);
        assert_eq!(
            db.student_work_paths(lesson_id, ivan.id).await.unwrap(),
            ["diskname3"]
        );
        assert!(db.student_work_paths(lesson_id, petr.id).await.unwrap().is_empty());

        // Очистка работ одного ученика не трогает другого.
        assert_eq!(db.work_count(lesson_id).await.unwrap(), 3);
        assert_eq!(db.clear_student_works(lesson_id, ivan.id).await.unwrap(), 2);
        assert_eq!(db.work_count(lesson_id).await.unwrap(), 1);
        assert_eq!(db.student_work_count(lesson_id, petr.id).await.unwrap(), 1);
        assert_eq!(db.clear_student_works(lesson_id, ivan.id).await.unwrap(), 0);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn releases_are_marked_once() {
        let path =
            std::env::temp_dir().join(format!("bot-test-releases-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite://{}", path.display());

        let db = Db::connect(&url).await.unwrap();
        assert!(db.mark_release("2026-10-28").await.unwrap());
        assert!(!db.mark_release("2026-10-28").await.unwrap());
        assert!(db.mark_release("2026-10-28.2").await.unwrap());
        drop(db);

        // После перезапуска отметка сохраняется.
        let db = Db::connect(&url).await.unwrap();
        assert!(!db.mark_release("2026-10-28").await.unwrap());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn sent_books_are_per_tutor() {
        let (db, path) = test_db("sent-books-owners").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let day = NaiveDate::from_ymd_opt(2026, 12, 3).unwrap();

        // Один и тот же день и выпуск помечаются каждым кабинетом отдельно.
        assert!(db.scoped(1).mark_digest(day).await.unwrap());
        assert!(!db.scoped(1).mark_digest(day).await.unwrap());
        assert!(db.scoped(2).mark_digest(day).await.unwrap());
        assert!(!db.scoped(2).mark_digest(day).await.unwrap());
        assert!(db.scoped(1).mark_release("2026-10-28").await.unwrap());
        assert!(!db.scoped(1).mark_release("2026-10-28").await.unwrap());
        assert!(db.scoped(2).mark_release("2026-10-28").await.unwrap());
        assert!(!db.scoped(2).mark_release("2026-10-28").await.unwrap());

        // Ключи отметок — пара (владелец, день) и (владелец, выпуск).
        let dup = sqlx::query("INSERT INTO digests_sent (owner_id, day) VALUES (1, ?)")
            .bind(day)
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            dup.contains("UNIQUE constraint failed: digests_sent.owner_id, digests_sent.day"),
            "{dup}"
        );
        let dup = sqlx::query("INSERT INTO releases_sent (owner_id, id) VALUES (1, '2026-10-28')")
            .execute(&db.pool)
            .await
            .unwrap_err()
            .to_string();
        assert!(
            dup.contains("UNIQUE constraint failed: releases_sent.owner_id, releases_sent.id"),
            "{dup}"
        );

        // Безвладельный дескриптор при двух кабинетах не пишет общую отметку.
        let err = db.mark_digest(day).await.unwrap_err().to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");
        let err = db.mark_release("2026-11-01").await.unwrap_err().to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Таблицы схемы до миграции владельцев: 29 таблиц подрядчика и семь общих.
    /// `tutors` сюда не входит: до миграции её ещё нет.
    fn legacy_tables() -> Vec<&'static str> {
        TENANT_TABLES
            .into_iter()
            .chain([
                "users",
                "sessions",
                "web_logins",
                "web_accounts",
                "devices",
                "telegram_links",
                "login_attempts",
            ])
            .collect()
    }

    /// Свежая база для тестов библиотеки тестов.
    async fn test_db(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-tests-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    /// Свежая база для тестов домена родителей.
    async fn parent_db(name: &str) -> (Db, std::path::PathBuf) {
        let path =
            std::env::temp_dir().join(format!("bot-test-parents-{name}-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let db = Db::connect(&format!("sqlite://{}", path.display()))
            .await
            .unwrap();
        (db, path)
    }

    async fn pupil(db: &Db, id: i64, name: &str) -> Student {
        db.upsert_user(&user(id, None, name)).await.unwrap();
        db.add_student(id, name, None).await.unwrap()
    }

    #[tokio::test]
    async fn tests_crud_and_snapshots() {
        use chrono::SubsecRound;
        let (db, path) = test_db("crud").await;
        let now = Utc::now().trunc_subsecs(0);
        let ivan = pupil(&db, 1, "Иван").await;

        let test = db
            .create_test("Тест 1", "{\"v\":1}", "{\"q1\":\"a\"}", false, false, now)
            .await
            .unwrap();
        assert_eq!(test.title, "Тест 1");
        assert!(!test.allow_retakes);
        assert!(!test.pausable);
        assert_eq!(db.tests().await.unwrap().len(), 1);
        assert_eq!(db.test_assignment_count(test.id).await.unwrap(), 0);

        // Назначение со снимком: правка библиотеки его не меняет.
        let assignments = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now)
            .await
            .unwrap();
        assert_eq!(assignments.len(), 1);
        let assignment = assignments[0].clone();
        assert_eq!(assignment.student_id, ivan.id);
        assert_eq!(assignment.lesson_id, None);
        assert_eq!(assignment.draft, None);
        assert_eq!(assignment.paused_at, None);
        assert_eq!(assignment.attempt_version, 0);
        assert!(
            db.update_test(test.id, "Тест 2", "{\"v\":2}", "{\"q1\":\"b\"}", true, true)
                .await
                .unwrap()
        );
        let stored = db.assignment(assignment.id).await.unwrap().unwrap();
        assert_eq!(stored.json, "{\"v\":1}");
        assert_eq!(stored.answers, "{\"q1\":\"a\"}");
        let info = db.assignments_for_test(test.id).await.unwrap();
        assert_eq!(info.len(), 1);
        assert_eq!(info[0].title, "Тест 2");
        assert_eq!(info[0].student_name, "Иван");
        assert!(info[0].allow_retakes);
        assert!(info[0].pausable);
        assert_eq!(info[0].status, None);
        assert_eq!(db.test_assignment_count(test.id).await.unwrap(), 1);

        // Сдачи: последняя считается, проверка меняет статус.
        assert_eq!(db.submission_count(assignment.id).await.unwrap(), 0);
        assert!(db.latest_submission(assignment.id).await.unwrap().is_none());
        let first = db
            .add_submission(assignment.id, "{\"q1\":\"a\"}", Some(1), Some(1), now)
            .await
            .unwrap();
        assert_eq!(first.status, SubmissionStatus::Submitted);
        let second = db
            .add_submission(assignment.id, "{\"q1\":\"b\"}", Some(0), Some(1), now)
            .await
            .unwrap();
        let latest = db.latest_submission(assignment.id).await.unwrap().unwrap();
        assert_eq!(latest.id, second.id);
        assert_eq!(db.submission_count(assignment.id).await.unwrap(), 2);
        let info = db.assignments_for_student(ivan.id).await.unwrap();
        assert_eq!(info[0].status, Some(SubmissionStatus::Submitted));
        assert_eq!(info[0].auto_score, Some(0));
        assert!(
            db.review_submission(second.id, "5", Some("Молодец"), now)
                .await
                .unwrap()
        );
        let latest = db.latest_submission(assignment.id).await.unwrap().unwrap();
        assert_eq!(latest.status, SubmissionStatus::Reviewed);
        assert_eq!(latest.grade.as_deref(), Some("5"));
        assert_eq!(latest.comment.as_deref(), Some("Молодец"));
        assert!(latest.reviewed_at.is_some());
        assert!(!db.review_submission(second.id + 100, "5", None, now).await.unwrap());

        // Файлы ответов.
        let upload = db
            .add_upload(assignment.id, "q2_file", "ответ.pdf", "application/pdf", 10, "abc", now)
            .await
            .unwrap();
        assert_eq!(db.upload(upload.id).await.unwrap().unwrap().filename, "ответ.pdf");
        assert_eq!(db.uploads_for_assignment(assignment.id).await.unwrap().len(), 1);

        // Удаление: назначения и сдачи убираются явно, библиотечный тест отдельно.
        assert!(db.delete_assignment(assignment.id).await.unwrap());
        assert!(db.assignment(assignment.id).await.unwrap().is_none());
        assert!(db.delete_test(test.id).await.unwrap());
        assert!(!db.delete_test(test.id).await.unwrap());
        assert!(db.test_by_id(test.id).await.unwrap().is_none());
        assert!(!db.update_test(test.id, "x", "{}", "{}", false, false).await.unwrap());
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn paused_attempt_versions() {
        let (db, path) = test_db("pause").await;
        let now = Utc::now().trunc_subsecs(0);
        let later = now + TimeDelta::minutes(5);
        let ivan = pupil(&db, 1, "Иван").await;
        let petr = pupil(&db, 2, "Пётр").await;
        let test = db
            .create_test("С паузой", "{}", "{}", true, true, now)
            .await
            .unwrap();
        assert!(test.pausable);
        let assignment = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(assignment.draft, None);
        assert_eq!(assignment.paused_at, None);
        assert_eq!(assignment.attempt_version, 0);
        let identity = assignment.identity();

        // Чужой ученик не паузит, не продолжает и не сдаёт это назначение.
        assert_eq!(
            db.pause_attempt(assignment.id, petr.id, identity.clone(), "{}", 0, now)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Missing
        );
        assert_eq!(
            db.resume_attempt(assignment.id, petr.id, identity.clone(), 0)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Missing
        );
        assert_eq!(
            db.submit_attempt(
                assignment.id,
                petr.id,
                identity.clone(),
                "{}",
                None,
                None,
                Some(0),
                now,
            )
            .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Missing
        );

        // Пауза сохраняет черновик и время, поднимает версию.
        let (paused, pausable) = db
            .pause_attempt(assignment.id, ivan.id, identity.clone(), "{\"q1\":\"a\"}", 0, now)
            .await
            .unwrap()
            .unwrap();
        assert!(pausable);
        assert_eq!(paused.draft.as_deref(), Some("{\"q1\":\"a\"}"));
        assert_eq!(paused.paused_at, Some(now));
        assert_eq!(paused.attempt_version, 1);
        // Один снапшот отдаёт живой флаг, черновик и отсутствие сдачи.
        let (info, row, submission) = db.assignment_state(assignment.id).await.unwrap().unwrap();
        assert!(info.pausable);
        assert_eq!(row.draft.as_deref(), Some("{\"q1\":\"a\"}"));
        assert!(submission.is_none());

        // Загрузка проверяет ученика и паузу под тем же write-lock.
        assert_eq!(
            db.add_attempt_upload(
                assignment.id,
                petr.id,
                identity.clone(),
                "q3_file",
                "a.pdf",
                "application/pdf",
                3,
                "staged",
                now,
            )
            .await
            .unwrap()
            .unwrap_err(),
            AttemptRefusal::Missing
        );
        assert_eq!(
            db.add_attempt_upload(
                assignment.id,
                ivan.id,
                identity.clone(),
                "q3_file",
                "a.pdf",
                "application/pdf",
                3,
                "staged",
                now,
            )
            .await
            .unwrap()
            .unwrap_err(),
            AttemptRefusal::Paused
        );
        assert!(db.uploads_for_assignment(assignment.id).await.unwrap().is_empty());

        // Повтор с текущей версией ничего не перезаписывает.
        let (again, _) = db
            .pause_attempt(assignment.id, ivan.id, identity.clone(), "{\"q1\":\"b\"}", 1, later)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(again.draft.as_deref(), Some("{\"q1\":\"a\"}"));
        assert_eq!(again.paused_at, Some(now));
        assert_eq!(again.attempt_version, 1);

        // Устаревшая версия — отказ.
        assert_eq!(
            db.pause_attempt(assignment.id, ivan.id, identity.clone(), "{}", 0, later)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Changed
        );

        // Продолжение снимает паузу, но не черновик.
        let (resumed, _) = db
            .resume_attempt(assignment.id, ivan.id, identity.clone(), 1)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resumed.paused_at, None);
        assert_eq!(resumed.draft.as_deref(), Some("{\"q1\":\"a\"}"));
        assert_eq!(resumed.attempt_version, 2);
        let (noop, _) = db
            .resume_attempt(assignment.id, ivan.id, identity.clone(), 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(noop.paused_at, None);
        assert_eq!(noop.attempt_version, 2);

        // Сдача чистит черновик и паузу, поднимает версию.
        let submission = db
            .submit_attempt(
                assignment.id,
                ivan.id,
                identity.clone(),
                "{\"q1\":\"a\"}",
                Some(1),
                Some(1),
                Some(2),
                now,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(submission.status, SubmissionStatus::Submitted);
        let stored = db.assignment(assignment.id).await.unwrap().unwrap();
        assert_eq!(stored.draft, None);
        assert_eq!(stored.paused_at, None);
        assert_eq!(stored.attempt_version, 3);
        let (state_info, state_row, state_submission) =
            db.assignment_state(assignment.id).await.unwrap().unwrap();
        assert_eq!(state_info.status, Some(SubmissionStatus::Submitted));
        assert_eq!(state_row.draft, None);
        assert_eq!(state_submission.unwrap().id, submission.id);

        // Устаревшая версия сдачи при разрешённых пересдачах — отказ.
        assert_eq!(
            db.submit_attempt(assignment.id, ivan.id, identity.clone(), "{}", None, None, Some(2), now)
                .await
                .unwrap().unwrap_err(),
            AttemptRefusal::Changed
        );
        // Пересдача с текущей версией проходит.
        let second = db
            .submit_attempt(
                assignment.id,
                ivan.id,
                identity.clone(),
                "{\"q1\":\"b\"}",
                None,
                None,
                Some(3),
                now,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(db.assignment(assignment.id).await.unwrap().unwrap().attempt_version, 4);

        // Пауза во время пересдачи, проверка закрывает продолжение.
        let (paused, _) = db
            .pause_attempt(assignment.id, ivan.id, identity.clone(), "{\"q1\":\"c\"}", 4, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.attempt_version, 5);
        db.review_submission(second.id, "5", None, now).await.unwrap();
        assert_eq!(
            db.resume_attempt(assignment.id, ivan.id, identity.clone(), 5)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Reviewed
        );

        // Проверенная попытка не паузится и не сдаётся.
        let reviewed = db
            .create_test("Проверенный", "{}", "{}", true, true, now)
            .await
            .unwrap();
        let reviewed_id = db
            .assign_test(reviewed.id, &[ivan.id], None, &reviewed.json, &reviewed.answers, now)
            .await
            .unwrap()[0]
            .id;
        let reviewed_identity = db.assignment(reviewed_id).await.unwrap().unwrap().identity();
        let first = db
            .submit_attempt(reviewed_id, ivan.id, reviewed_identity.clone(), "{}", None, None, None, now)
            .await
            .unwrap()
            .unwrap();
        db.review_submission(first.id, "5", None, now).await.unwrap();
        assert_eq!(
            db.pause_attempt(reviewed_id, ivan.id, reviewed_identity.clone(), "{}", 1, now)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Reviewed
        );
        assert_eq!(
            db.submit_attempt(
                reviewed_id,
                ivan.id,
                reviewed_identity,
                "{}",
                None,
                None,
                Some(1),
                now,
            )
            .await
            .unwrap().unwrap_err(),
            AttemptRefusal::Reviewed
        );

        // Без пересдач вторая сдача и новая пауза закрыты.
        let single = db
            .create_test("Одна попытка", "{}", "{}", false, true, now)
            .await
            .unwrap();
        let single_id = db
            .assign_test(single.id, &[ivan.id], None, &single.json, &single.answers, now)
            .await
            .unwrap()[0]
            .id;
        let single_identity = db.assignment(single_id).await.unwrap().unwrap().identity();
        db.submit_attempt(single_id, ivan.id, single_identity.clone(), "{}", None, None, None, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.submit_attempt(single_id, ivan.id, single_identity.clone(), "{}", None, None, None, now)
                .await
                .unwrap().unwrap_err(),
            AttemptRefusal::Closed
        );
        assert_eq!(
            db.pause_attempt(single_id, ivan.id, single_identity.clone(), "{}", 1, now)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Closed
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn recreated_assignment_identity() {
        use chrono::{SubsecRound, TimeDelta};
        let (db, path) = test_db("recreate").await;
        let now = Utc::now().trunc_subsecs(0);
        let later = now + TimeDelta::minutes(5);
        let ivan = pupil(&db, 1, "Иван").await;
        let test = db
            .create_test("С паузой", "{}", "{}", true, true, now)
            .await
            .unwrap();
        let first = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, now)
            .await
            .unwrap()
            .remove(0);
        let stale = first.identity();

        // Без AUTOINCREMENT SQLite выдаёт новой строке id наибольшей,
        // поэтому удалённое и созданное заново назначение получает тот же id.
        assert!(db.delete_assignment(first.id).await.unwrap());
        let second = db
            .assign_test(test.id, &[ivan.id], None, &test.json, &test.answers, later)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(second.id, first.id);
        assert!(!stale.matches(&second));

        // Запрос со снимком старой строки не трогает новую попытку.
        assert_eq!(
            db.pause_attempt(second.id, ivan.id, stale.clone(), "{}", 0, now)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Missing
        );
        assert_eq!(
            db.resume_attempt(second.id, ivan.id, stale.clone(), 0)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Missing
        );
        assert_eq!(
            db.submit_attempt(second.id, ivan.id, stale.clone(), "{}", None, None, Some(0), now)
                .await
                .unwrap()
                .unwrap_err(),
            AttemptRefusal::Missing
        );
        assert_eq!(
            db.add_attempt_upload(
                second.id,
                ivan.id,
                stale,
                "q3_file",
                "a.pdf",
                "application/pdf",
                3,
                "staged",
                now,
            )
            .await
            .unwrap()
            .unwrap_err(),
            AttemptRefusal::Missing
        );
        let fresh = db.assignment(second.id).await.unwrap().unwrap();
        assert_eq!(fresh.attempt_version, 0);
        assert_eq!(fresh.draft, None);
        assert!(db.uploads_for_assignment(second.id).await.unwrap().is_empty());

        // С собственной идентичностью новая строка пишется как обычно.
        let (paused, _) = db
            .pause_attempt(second.id, ivan.id, fresh.identity(), "{\"q1\":\"a\"}", 0, now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.attempt_version, 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn assignments_per_lesson_and_student() {
        use chrono::{SubsecRound, TimeDelta};
        let (db, path) = test_db("lesson").await;
        let now = Utc::now().trunc_subsecs(0);
        let ivan = pupil(&db, 1, "Иван").await;
        let petr = pupil(&db, 2, "Пётр").await;
        let group = db.upsert_group("Python").await.unwrap();
        db.toggle_member(group.id, ivan.id).await.unwrap();
        db.toggle_member(group.id, petr.id).await.unwrap();
        let start = now + TimeDelta::days(1);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Group(group.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let test = db.create_test("Тест", "{}", "{}", false, false, now).await.unwrap();

        // Группа раскрылась в две строки, у каждой свой снимок и сдача.
        let assignments = db
            .assign_test(test.id, &[ivan.id, petr.id], Some(lesson_id), "{}", "{}", now)
            .await
            .unwrap();
        assert_eq!(assignments.len(), 2);
        db.add_submission(assignments[0].id, "{}", None, None, now)
            .await
            .unwrap();
        assert_eq!(db.lesson_test_count(lesson_id).await.unwrap(), 2);
        assert_eq!(db.student_lesson_test_count(lesson_id, ivan.id).await.unwrap(), 1);
        let all = db.assignments_for_lesson(lesson_id, None).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].lesson_start, Some(start));
        assert_eq!(all[0].status, Some(SubmissionStatus::Submitted));
        assert_eq!(all[1].status, None);
        let own = db.assignments_for_lesson(lesson_id, Some(petr.id)).await.unwrap();
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].student_name, "Пётр");

        // Уроки цели для выбора при назначении.
        let target = db
            .target_lessons_from(Who::Group(group.id), now)
            .await
            .unwrap();
        assert_eq!(target.len(), 1);
        assert_eq!(target[0].id, lesson_id);
        assert!(
            db.target_lessons_from(Who::Student(ivan.id), now)
                .await
                .unwrap()
                .is_empty()
        );
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_folders_create_list_and_move() {
        use chrono::SubsecRound;
        let (db, path) = test_db("folders").await;
        let now = Utc::now().trunc_subsecs(0);
        seed_tutor(&db, 1, "Первый", "active").await;

        let algebra = db
            .create_test_folder("Алгебра", now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(algebra.name, "Алгебра");
        // Повтор без учёта регистра — ожидаемый итог, а не ошибка базы.
        assert!(
            db.create_test_folder("алгебра", now)
                .await
                .unwrap()
                .is_none()
        );
        db.create_test_folder("Геометрия", now)
            .await
            .unwrap()
            .unwrap();
        let names: Vec<_> = db
            .test_folders()
            .await
            .unwrap()
            .into_iter()
            .map(|folder| folder.name)
            .collect();
        assert_eq!(names, ["Алгебра", "Геометрия"]);

        let test = db
            .create_test("Тест", "{}", "{}", false, false, now)
            .await
            .unwrap();
        assert_eq!(test.folder_id, None);
        assert_eq!(
            db.set_test_folder(test.id, Some(algebra.id))
                .await
                .unwrap(),
            FolderMove::Moved
        );
        assert_eq!(
            db.test_by_id(test.id).await.unwrap().unwrap().folder_id,
            Some(algebra.id)
        );
        assert_eq!(db.tests().await.unwrap()[0].folder_id, Some(algebra.id));

        // Снятие из папки и отсутствующие тест/папка различаются итогом.
        assert_eq!(
            db.set_test_folder(test.id, None).await.unwrap(),
            FolderMove::Moved
        );
        assert_eq!(db.test_by_id(test.id).await.unwrap().unwrap().folder_id, None);
        assert_eq!(
            db.set_test_folder(test.id, Some(999)).await.unwrap(),
            FolderMove::FolderNotFound
        );
        assert_eq!(db.test_by_id(test.id).await.unwrap().unwrap().folder_id, None);
        assert_eq!(
            db.set_test_folder(999, Some(algebra.id)).await.unwrap(),
            FolderMove::TestNotFound
        );

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_folders_are_per_tutor() {
        use chrono::SubsecRound;
        let (db, path) = test_db("folders-owners").await;
        let now = Utc::now().trunc_subsecs(0);
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;

        // Одинаковое имя допустимо в разных кабинетах.
        let own = db
            .scoped(1)
            .create_test_folder("Алгебра", now)
            .await
            .unwrap()
            .unwrap();
        let foreign = db
            .scoped(2)
            .create_test_folder("алгебра", now)
            .await
            .unwrap()
            .unwrap();
        let visible: Vec<_> = db
            .scoped(1)
            .test_folders()
            .await
            .unwrap()
            .into_iter()
            .map(|folder| folder.id)
            .collect();
        assert_eq!(visible, [own.id]);

        let test = db
            .scoped(1)
            .create_test("Свой", "{}", "{}", false, false, now)
            .await
            .unwrap();
        let foreign_test = db
            .scoped(2)
            .create_test("Чужой", "{}", "{}", false, false, now)
            .await
            .unwrap();

        // Чужая папка выглядит отсутствующей, свой тест остаётся без папки.
        assert_eq!(
            db.scoped(1)
                .set_test_folder(test.id, Some(foreign.id))
                .await
                .unwrap(),
            FolderMove::FolderNotFound
        );
        assert_eq!(db.scoped(1).test_by_id(test.id).await.unwrap().unwrap().folder_id, None);

        // Чужой тест не виден и не переносится даже в свою папку.
        assert_eq!(
            db.scoped(1)
                .set_test_folder(foreign_test.id, Some(own.id))
                .await
                .unwrap(),
            FolderMove::TestNotFound
        );
        assert_eq!(
            db.scoped(2)
                .test_by_id(foreign_test.id)
                .await
                .unwrap()
                .unwrap()
                .folder_id,
            None
        );

        assert_eq!(
            db.scoped(1)
                .set_test_folder(test.id, Some(own.id))
                .await
                .unwrap(),
            FolderMove::Moved
        );

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// База без кабинетов: уникальность имён держит частичный индекс
    /// `owner_id IS NULL`, а не обычный индекс по паре с NULL.
    #[tokio::test]
    async fn test_folders_legacy_names_are_unique() {
        use chrono::SubsecRound;
        let (db, path) = test_db("folders-legacy").await;
        let now = Utc::now().trunc_subsecs(0);

        assert!(
            db.create_test_folder("Алгебра", now)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            db.create_test_folder("алгебра", now)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(db.test_folders().await.unwrap().len(), 1);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Папка из базы без кабинетов получает владельца при первом старте с
    /// кабинетом: иначе после появления репетитора она стала бы невидимой.
    #[tokio::test]
    async fn test_folders_from_a_legacy_base_are_adopted() {
        use chrono::SubsecRound;
        let (db, path) = test_db("folders-adopt").await;
        let now = Utc::now().trunc_subsecs(0);

        // Пока кабинетов нет, папка и тест пишутся без владельца.
        let folder = db
            .create_test_folder("Алгебра", now)
            .await
            .unwrap()
            .unwrap();
        let test = db
            .create_test("Тест", "{}", "{}", false, false, now)
            .await
            .unwrap();
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM test_folders WHERE id = ?")
                .bind(folder.id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, None);

        db.bootstrap_owner(1).await.unwrap();

        // Появившийся кабинет видит прежнюю папку и кладёт в неё прежний тест.
        let ids: Vec<i64> = db
            .scoped(1)
            .test_folders()
            .await
            .unwrap()
            .into_iter()
            .map(|folder| folder.id)
            .collect();
        assert_eq!(ids, [folder.id]);
        assert_eq!(
            db.scoped(1)
                .set_test_folder(test.id, Some(folder.id))
                .await
                .unwrap(),
            FolderMove::Moved
        );
        assert_eq!(
            db.scoped(1)
                .test_by_id(test.id)
                .await
                .unwrap()
                .unwrap()
                .folder_id,
            Some(folder.id)
        );

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_library_is_per_tutor() {
        use chrono::SubsecRound;
        let (db, path) = test_db("tests-owners").await;
        let now = Utc::now().trunc_subsecs(0);
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        let own_student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign_student = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();

        let own = db
            .scoped(1)
            .create_test("Свой", "{\"v\":1}", "{}", false, false, now)
            .await
            .unwrap();
        let foreign = db
            .scoped(2)
            .create_test("Чужой", "{\"v\":2}", "{}", false, false, now)
            .await
            .unwrap();

        // Чужая библиотека не видна и не меняется; своя — на месте.
        let ids: Vec<i64> = db
            .scoped(1)
            .tests()
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect();
        assert_eq!(ids, [own.id]);
        assert!(db.scoped(1).test_by_id(foreign.id).await.unwrap().is_none());
        assert!(
            !db.scoped(1)
                .update_test(foreign.id, "Взлом", "{}", "{}", true, false)
                .await
                .unwrap()
        );
        assert!(!db.scoped(1).delete_test(foreign.id).await.unwrap());
        let untouched = db.scoped(2).test_by_id(foreign.id).await.unwrap().unwrap();
        assert_eq!(untouched.title, "Чужой");

        // Чужой тест или ученик отвергаются до вставки.
        let err = db
            .scoped(1)
            .assign_test(foreign.id, &[own_student.id], None, "{}", "{}", now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("тест вне кабинета"), "{err}");
        let err = db
            .scoped(1)
            .assign_test(own.id, &[foreign_student.id], None, "{}", "{}", now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ученик вне кабинета"), "{err}");
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_assignments")
                .await
                .unwrap(),
            0
        );

        // Свой тест без назначений удаляется.
        assert!(db.scoped(1).delete_test(own.id).await.unwrap());
        assert!(db.scoped(1).test_by_id(own.id).await.unwrap().is_none());

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn test_assignments_and_uploads_are_per_tutor() {
        use chrono::SubsecRound;
        let (db, path) = test_db("assignments-owners").await;
        let now = Utc::now().trunc_subsecs(0);
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        let own_student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign_student = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        let own = db
            .scoped(1)
            .create_test("Свой", "{\"v\":1}", "{}", true, false, now)
            .await
            .unwrap();
        let Booking::Added(own_lessons) = db
            .scoped(1)
            .add_lessons(Who::Student(own_student.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let own_lesson = own_lessons[0].id;
        let Booking::Added(foreign_lessons) = db
            .scoped(2)
            .add_lessons(Who::Student(foreign_student.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let foreign_lesson = foreign_lessons[0].id;

        let a = db
            .scoped(1)
            .assign_test(
                own.id,
                &[own_student.id],
                Some(own_lesson),
                "{\"v\":1}",
                "{}",
                now,
            )
            .await
            .unwrap()
            .remove(0);

        // Чужое назначение и его урок выглядят отсутствующими; своё видно целым.
        assert!(db.scoped(2).assignment(a.id).await.unwrap().is_none());
        assert!(
            db.scoped(2)
                .assignments_for_test(own.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.scoped(2)
                .assignments_for_lesson(own_lesson, None)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.scoped(2)
                .assignments_for_student(own_student.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.scoped(1)
                .assignments_for_lesson(foreign_lesson, None)
                .await
                .unwrap()
                .is_empty()
        );
        let own_info = db.scoped(1).assignments_for_test(own.id).await.unwrap();
        assert_eq!(own_info.len(), 1);
        assert_eq!(own_info[0].title, "Свой");
        assert_eq!(own_info[0].student_name, "Иван");
        assert_eq!(own_info[0].lesson_start, Some(at(10, 11).start));

        // Чужая сдача не пишется и не видна; своя проверяется.
        let err = db
            .scoped(2)
            .add_submission(a.id, "{}", None, None, now)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("назначение вне кабинета"),
            "{err}"
        );
        let sub = db
            .scoped(1)
            .add_submission(a.id, "{}", Some(1), Some(1), now)
            .await
            .unwrap();
        assert!(db.scoped(2).latest_submission(a.id).await.unwrap().is_none());
        assert_eq!(db.scoped(2).submission_count(a.id).await.unwrap(), 0);
        assert!(db.scoped(1).latest_submission(a.id).await.unwrap().is_some());
        assert_eq!(db.scoped(1).submission_count(a.id).await.unwrap(), 1);
        assert!(
            !db.scoped(2)
                .review_submission(sub.id, "5", None, now)
                .await
                .unwrap()
        );
        assert!(
            db.scoped(1)
                .review_submission(sub.id, "5", None, now)
                .await
                .unwrap()
        );

        // Чужая загрузка не пишется и не видна; счётчики уроков свои.
        let err = db
            .scoped(2)
            .add_upload(a.id, "q1", "a.png", "image/png", 1, "rnd", now)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("назначение вне кабинета"),
            "{err}"
        );
        let u = db
            .scoped(1)
            .add_upload(a.id, "q1", "a.png", "image/png", 1, "rnd", now)
            .await
            .unwrap();
        assert!(db.scoped(2).upload(u.id).await.unwrap().is_none());
        assert!(
            db.scoped(2)
                .uploads_for_assignment(a.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.scoped(1).uploads_for_assignment(a.id).await.unwrap().len(),
            1
        );
        assert_eq!(db.scoped(1).lesson_test_count(own_lesson).await.unwrap(), 1);
        assert_eq!(
            db.scoped(1)
                .student_lesson_test_count(own_lesson, own_student.id)
                .await
                .unwrap(),
            1
        );
        assert_eq!(db.scoped(2).lesson_test_count(own_lesson).await.unwrap(), 0);
        assert_eq!(
            db.scoped(2)
                .student_lesson_test_count(own_lesson, own_student.id)
                .await
                .unwrap(),
            0
        );

        // Чужое удаление ничего не трогает; своё убирает детей вместе с родителем.
        assert!(!db.scoped(2).delete_assignment(a.id).await.unwrap());
        assert!(db.scoped(1).assignment(a.id).await.unwrap().is_some());
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_submissions")
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_uploads")
                .await
                .unwrap(),
            1
        );
        assert!(db.scoped(1).delete_assignment(a.id).await.unwrap());
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_submissions")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_uploads")
                .await
                .unwrap(),
            0
        );

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_student_created_with_negative_id() {
        let (db, path) = open_web("create").await;
        // Положительный Telegram id не сдвигает последовательность синтетических id.
        db.upsert_user(&user(100, Some("ivan"), "Иван"))
            .await
            .unwrap();

        let ws = db
            .create_web_student("Маша", Some("9 класс"), "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ws.student.user_id, -1);
        assert!(ws.student.active);
        assert_eq!(ws.student.name, "Маша");
        assert_eq!(ws.student.note.as_deref(), Some("9 класс"));
        assert_eq!(ws.login, "79991234567");
        assert_eq!(ws.password.len(), 10);

        let u = db.user_by_id(-1).await.unwrap().unwrap();
        assert_eq!(u.username, None);
        assert_eq!(u.name, "Маша");

        let (id, hash, _) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(id, -1);
        assert!(web_account::verify_password(&ws.password, &hash));
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );
        assert!(
            db.active_students()
                .await
                .unwrap()
                .iter()
                .any(|s| s.name == "Маша")
        );

        let second = db
            .create_web_student("Петя", None, "89991234568")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.student.user_id, -2);
        assert_eq!(second.login, "79991234568");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_student_refusals_leave_no_rows() {
        let (db, path) = open_web("refusals").await;

        let bad = db.create_web_student("Маша", None, "123").await.unwrap();
        assert_eq!(bad.unwrap_err(), WebAccountError::BadPhone);
        assert!(db.users().await.unwrap().is_empty());
        assert!(db.active_students().await.unwrap().is_empty());

        db.create_web_student("Маша", None, "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        // Тот же номер в другом формате: логин занят, откат не оставляет строк.
        let taken = db
            .create_web_student("Другая", None, "8 (999) 123-45-67")
            .await
            .unwrap();
        assert_eq!(taken.unwrap_err(), WebAccountError::LoginTaken);
        assert_eq!(db.users().await.unwrap().len(), 1);
        assert_eq!(db.active_students().await.unwrap().len(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_login_stays_taken_after_deactivation() {
        let (db, path) = open_web("deactivate").await;
        db.create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        assert!(db.deactivate_student(-1).await.unwrap());

        let taken = db
            .create_web_student("Другая", None, "+7 (999) 123-45-67")
            .await
            .unwrap();
        assert_eq!(taken.unwrap_err(), WebAccountError::LoginTaken);
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn deactivation_revokes_sessions_and_web_logins() {
        let (db, path) = open_web("deactivate-revoke").await;
        db.create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        db.create_session(-1, "h1", now, expires).await.unwrap();
        db.create_web_login("tok", -1, now, web_login::expires_at(now))
            .await
            .unwrap();

        // Деактивация отзывает сессию и ссылку входа, но оставляет аккаунт и логин.
        assert!(db.deactivate_student(-1).await.unwrap());
        assert_eq!(db.session_user("h1", now).await.unwrap(), None);
        assert_eq!(
            db.take_web_login("tok", now).await.unwrap(),
            Err(WebLoginError::NotFound)
        );
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );
        assert!(db.user_by_id(-1).await.unwrap().is_some());

        // Повторная деактивация ничего не меняет и не трогает живую сессию.
        db.create_session(-1, "h2", now, expires).await.unwrap();
        assert!(!db.deactivate_student(-1).await.unwrap());
        assert_eq!(db.session_user("h2", now).await.unwrap(), Some(-1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn deactivation_revokes_parent_access() {
        let (db, path) = open_web("deactivate-parent-revoke").await;
        db.create_web_parent("Ольга", "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        db.create_session(-1, "h1", now, expires).await.unwrap();
        db.create_web_login("tok", -1, now, web_login::expires_at(now))
            .await
            .unwrap();

        assert!(db.deactivate_parent(-1).await.unwrap());
        assert_eq!(db.session_user("h1", now).await.unwrap(), None);
        assert_eq!(
            db.take_web_login("tok", now).await.unwrap(),
            Err(WebLoginError::NotFound)
        );
        assert_eq!(
            db.login_by_user_id(-1).await.unwrap().as_deref(),
            Some("79991234567")
        );
        assert!(db.user_by_id(-1).await.unwrap().is_some());

        db.create_session(-1, "h2", now, expires).await.unwrap();
        assert!(!db.deactivate_parent(-1).await.unwrap());
        assert_eq!(db.session_user("h2", now).await.unwrap(), Some(-1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn deactivation_revokes_only_own_workspace_access() {
        let (db, path) = test_db("deactivate-workspace").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Общий")).await.unwrap();
        db.upsert_user(&user(11, None, "Только первый")).await.unwrap();
        db.scoped(1).add_student(10, "Общий", None).await.unwrap();
        db.scoped(2).add_student(10, "Общий", None).await.unwrap();
        db.scoped(1)
            .add_student(11, "Только первый", None)
            .await
            .unwrap();

        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        // Строки, привязанные к A, к B, и прежние строки без кабинета.
        db.scoped(1).create_session(10, "a-shared", now, expires).await.unwrap();
        db.scoped(2).create_session(10, "b-shared", now, expires).await.unwrap();
        db.create_session(10, "legacy-shared", now, expires).await.unwrap();
        db.scoped(1)
            .create_web_login("a-login", 10, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.scoped(2)
            .create_web_login("b-login", 10, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.create_web_login("legacy-login", 10, now, web_login::expires_at(now))
            .await
            .unwrap();
        // Те же три формы для пользователя только первого кабинета.
        db.scoped(1).create_session(11, "a-only", now, expires).await.unwrap();
        db.create_session(11, "legacy-only", now, expires).await.unwrap();
        db.scoped(1)
            .create_web_login("a-only-login", 11, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.create_web_login("legacy-only-login", 11, now, web_login::expires_at(now))
            .await
            .unwrap();

        assert!(db.scoped(1).deactivate_student(10).await.unwrap());
        assert!(db.scoped(1).deactivate_student(11).await.unwrap());

        // Строки кабинета A отозваны у обоих.
        assert_eq!(db.session_user("a-shared", now).await.unwrap(), None);
        assert_eq!(db.session_user("a-only", now).await.unwrap(), None);
        assert_eq!(db.web_login_tutor("a-login").await.unwrap(), None);
        assert_eq!(db.web_login_tutor("a-only-login").await.unwrap(), None);
        // У общего пользователя живы строки B, и прежняя строка не отозвана:
        // она обслуживает B, а не удалённый кабинет A.
        assert_eq!(db.session_user("b-shared", now).await.unwrap(), Some(10));
        assert_eq!(db.session_user("legacy-shared", now).await.unwrap(), Some(10));
        assert_eq!(db.web_login_tutor("b-login").await.unwrap(), Some(Some(2)));
        assert_eq!(db.web_login_tutor("legacy-login").await.unwrap(), Some(None));
        // У пользователя без другого кабинета прежняя строка отозвана.
        assert_eq!(db.session_user("legacy-only", now).await.unwrap(), None);
        assert_eq!(db.web_login_tutor("legacy-only-login").await.unwrap(), None);

        // Последний кабинет: его строки и прежняя строка пользователя уходят.
        assert!(db.scoped(2).deactivate_student(10).await.unwrap());
        assert_eq!(db.session_user("b-shared", now).await.unwrap(), None);
        assert_eq!(db.session_user("legacy-shared", now).await.unwrap(), None);
        assert_eq!(db.web_login_tutor("b-login").await.unwrap(), None);
        assert_eq!(db.web_login_tutor("legacy-login").await.unwrap(), None);
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_password_reset_replaces_hash() {
        let (db, path) = open_web("reset").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        let ws = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        // Сброс отзывает живую сессию и неиспользованную ссылку входа.
        db.create_session(-1, "h1", now, expires).await.unwrap();
        db.create_web_login("tok", -1, now, web_login::expires_at(now))
            .await
            .unwrap();

        let old = ws.password;
        let new = db.reset_web_password(-1).await.unwrap().unwrap();
        assert_ne!(new, old);
        assert_eq!(new.len(), 10);
        assert_eq!(db.session_user("h1", now).await.unwrap(), None);
        assert_eq!(
            db.take_web_login("tok", now).await.unwrap(),
            Err(WebLoginError::NotFound)
        );

        let (_, hash, _) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert!(web_account::verify_password(&new, &hash));
        assert!(!web_account::verify_password(&old, &hash));

        // Нет входа по паролю: ни у несуществующего пользователя, ни у Telegram-ученика.
        assert_eq!(
            db.reset_web_password(999).await.unwrap(),
            Err(PasswordResetError::NoAccount)
        );
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        db.add_student(1, "Иван", None).await.unwrap();
        db.create_session(1, "h-tg", now, expires).await.unwrap();
        assert_eq!(
            db.reset_web_password(1).await.unwrap(),
            Err(PasswordResetError::NoAccount)
        );
        assert_eq!(db.session_user("h-tg", now).await.unwrap(), Some(1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_password_reset_stays_in_issuing_workspace() {
        let (db, path) = test_db("reset-issuing").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);

        // Вход web-ученика выдан кабинетом A, затем ученик вошёл в B и выбрал B.
        let web = db
            .scoped(1)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let user_id = web.student.user_id;
        let pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(pin, Some(1));
        db.scoped(1).create_session(user_id, "a-session", now, expires).await.unwrap();
        db.scoped(2).create_session(user_id, "b-session", now, expires).await.unwrap();
        db.scoped(1)
            .create_web_login("a-link", user_id, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.scoped(2)
            .create_web_login("b-link", user_id, now, web_login::expires_at(now))
            .await
            .unwrap();
        db.scoped(2).add_student(user_id, "Маша", None).await.unwrap();
        db.set_active_tutor(user_id, 2).await.unwrap();

        // A сбрасывает пароль: его вход остаётся A, B-сессия и B-ссылка не задеты.
        let new = db.scoped(1).reset_web_password(user_id).await.unwrap().unwrap();
        assert_ne!(new, web.password);
        let (_, hash, pin) = db
            .web_account_by_login(&web.login)
            .await
            .unwrap()
            .unwrap();
        assert!(web_account::verify_password(&new, &hash));
        assert_eq!(pin, Some(1));
        assert_eq!(db.session_user("a-session", now).await.unwrap(), None);
        assert_eq!(db.session_user("b-session", now).await.unwrap(), Some(user_id));
        assert_eq!(db.web_login_tutor("a-link").await.unwrap(), None);
        assert_eq!(db.web_login_tutor("b-link").await.unwrap(), Some(Some(2)));

        // B не может переписать пароль A: отказ, хеш и владелец на месте.
        let before = db.scoped(1).web_password_hash(user_id).await.unwrap().unwrap();
        assert_eq!(
            db.scoped(2).reset_web_password(user_id).await.unwrap(),
            Err(PasswordResetError::Shared)
        );
        assert_eq!(
            db.scoped(1).web_password_hash(user_id).await.unwrap(),
            Some(before.clone())
        );
        let pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(pin, Some(1));

        // Смена пароля самим пользователем в A сохраняет область и не трогает B.
        let new_hash = web_account::hash_password("свойпароль").unwrap();
        assert!(
            db.scoped(1)
                .change_web_password(user_id, &new_hash, "changed", now, expires)
                .await
                .unwrap()
        );
        let pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                .bind(user_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(pin, Some(1));
        assert_eq!(db.session_user("b-session", now).await.unwrap(), Some(user_id));
        assert_eq!(db.session_user("changed", now).await.unwrap(), Some(user_id));
        let changed_tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM sessions WHERE token_hash = 'changed'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(changed_tutor, Some(1));
        // Чужой кабинет не меняет вход, даже зная текущий пароль.
        assert!(
            !db.scoped(2)
                .change_web_password(user_id, &new_hash, "other", now, expires)
                .await
                .unwrap()
        );
        assert_eq!(db.session_user("other", now).await.unwrap(), None);

        // Нет входа — NoAccount до всякой проверки чужого членства.
        db.upsert_user(&user(20, None, "Без входа")).await.unwrap();
        db.scoped(2).add_student(20, "Без входа", None).await.unwrap();
        assert_eq!(
            db.scoped(1).reset_web_password(20).await.unwrap(),
            Err(PasswordResetError::NoAccount)
        );

        // Прежняя строка без владельца и чужая строка — Shared, ничего не меняется.
        db.exec_test_sql(&format!(
            "UPDATE web_accounts SET tutor_id = NULL WHERE user_id = {user_id}"
        ))
        .await
        .unwrap();
        let legacy_hash = db.scoped(1).web_password_hash(user_id).await.unwrap().unwrap();
        assert_eq!(
            db.scoped(1).reset_web_password(user_id).await.unwrap(),
            Err(PasswordResetError::Shared)
        );
        assert_eq!(
            db.scoped(1).web_password_hash(user_id).await.unwrap(),
            Some(legacy_hash)
        );

        // Один кабинет: законный сброс прежней строки работает и закрепляет владельца.
        let solo = db
            .scoped(1)
            .create_web_student("Петя", None, "89990000001")
            .await
            .unwrap()
            .unwrap();
        db.exec_test_sql(&format!(
            "UPDATE web_accounts SET tutor_id = NULL WHERE user_id = {}",
            solo.student.user_id
        ))
        .await
        .unwrap();
        let fresh = db
            .scoped(1)
            .reset_web_password(solo.student.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(fresh, solo.password);
        let pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = ?")
                .bind(solo.student.user_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(pin, Some(1));

        // Родитель, выданный A, с неактивной строкой в B сбрасывается только A.
        let parent = db
            .scoped(1)
            .create_web_parent("Ольга", "89990000002")
            .await
            .unwrap()
            .unwrap();
        db.exec_test_sql(&format!(
            "INSERT INTO parents (user_id, name, active, created_at, owner_id)
             VALUES ({}, 'Ольга', 0, '2026-12-01T00:00:00Z', 2)",
            parent.parent.user_id
        ))
        .await
        .unwrap();
        db.scoped(1)
            .reset_web_password(parent.parent.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.scoped(2)
                .reset_web_password(parent.parent.user_id)
                .await
                .unwrap(),
            Err(PasswordResetError::Shared)
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn change_web_password_revokes_and_replaces() {
        let (db, path) = open_web("change-password").await;
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        let ws = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        db.create_session(-1, "h-old", now, expires).await.unwrap();
        let old_hash = db.web_password_hash(-1).await.unwrap().unwrap();

        let new_hash = web_account::hash_password("новыйпароль").unwrap();
        assert!(
            db.change_web_password(-1, &new_hash, "h-new", now, expires)
                .await
                .unwrap()
        );

        // Старая сессия умерла, новая живёт; хеш заменён.
        assert_eq!(db.session_user("h-old", now).await.unwrap(), None);
        assert_eq!(db.session_user("h-new", now).await.unwrap(), Some(-1));
        let stored = db.web_password_hash(-1).await.unwrap().unwrap();
        assert!(web_account::verify_password("новыйпароль", &stored));
        assert!(!web_account::verify_password(&ws.password, &stored));
        assert_ne!(stored, old_hash);

        // Нет входа по паролю — false и ничего не меняется.
        assert!(
            !db.change_web_password(999, &new_hash, "h-999", now, expires)
                .await
                .unwrap()
        );
        assert_eq!(db.session_user("h-999", now).await.unwrap(), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn change_web_password_records_tutor() {
        let (db, path) = test_db("change-password-tutor").await;
        db.bootstrap_owner(1).await.unwrap();
        let _web = db
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let expires = now + TimeDelta::days(30);
        let new_hash = web_account::hash_password("новыйпароль").unwrap();

        assert!(
            db.scoped(1)
                .change_web_password(-1, &new_hash, "h-new", now, expires)
                .await
                .unwrap()
        );
        let tutor: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM sessions WHERE token_hash = 'h-new'")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(tutor, Some(1));
        let pin: Option<i64> =
            sqlx::query_scalar("SELECT tutor_id FROM web_accounts WHERE user_id = -1")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(pin, Some(1));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_account_lookups_miss() {
        let (db, path) = open_web("lookups").await;
        assert_eq!(db.web_account_by_login("70000000000").await.unwrap(), None);
        db.upsert_user(&user(1, None, "Иван")).await.unwrap();
        assert_eq!(db.login_by_user_id(1).await.unwrap(), None);
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn login_for_tutor_is_pinned_to_issuer() {
        let (db, path) = open_web("login-pinned").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        let web = db
            .scoped(1)
            .create_web_student("Маша", None, "89991234567")
            .await
            .unwrap()
            .unwrap();

        assert_eq!(
            db.scoped(1)
                .login_for_tutor(web.student.user_id)
                .await
                .unwrap()
                .as_deref(),
            Some(web.login.as_str())
        );
        assert_eq!(
            db.scoped(2)
                .login_for_tutor(web.student.user_id)
                .await
                .unwrap(),
            None
        );
        // Свой вход (для /api/me) остаётся глобальным.
        assert_eq!(
            db.login_by_user_id(web.student.user_id)
                .await
                .unwrap()
                .as_deref(),
            Some(web.login.as_str())
        );

        // Прежняя строка без владельца кабинету не показывается.
        db.exec_test_sql("UPDATE web_accounts SET tutor_id = NULL")
            .await
            .unwrap();
        assert_eq!(
            db.scoped(1)
                .login_for_tutor(web.student.user_id)
                .await
                .unwrap(),
            None
        );
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parent_invite_accept_once_and_reactivate() {
        use chrono::{TimeDelta, TimeZone};

        let (db, path) = parent_db("invite").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap();
        let week = now + TimeDelta::days(7);
        db.upsert_user(&user(1, Some("mama"), "Мария"))
            .await
            .unwrap();
        db.upsert_user(&user(2, None, "Пётр")).await.unwrap();

        let created = db
            .create_invite(
                "tokenP",
                "Мама Ивана",
                Some("мама Ивана"),
                InviteKind::Parent,
                now,
                week,
            )
            .await
            .unwrap();
        assert_eq!(created.kind, InviteKind::Parent);
        db.create_invite("tokenS", "Маша", None, InviteKind::Student, now, week)
            .await
            .unwrap();

        // Поиск по токену: kind виден вызывающей стороне.
        let found = db.invite_by_token("tokenP").await.unwrap().unwrap();
        assert_eq!(found.kind, InviteKind::Parent);
        assert_eq!(found.name, "Мама Ивана");
        assert!(db.invite_by_token("nope").await.unwrap().is_none());

        assert_eq!(
            db.accept_parent_invite("nope", 1, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );

        // Чужой kind не принимается, и приглашение остаётся неиспользованным.
        assert_eq!(
            db.accept_parent_invite("tokenS", 1, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );
        assert!(db.parent_by_user_id(1).await.unwrap().is_none());
        assert_eq!(
            db.invite_by_token("tokenS").await.unwrap().unwrap().used_by,
            None
        );
        assert_eq!(
            db.accept_invite("tokenP", 1, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::NotFound
        );
        assert!(db.student_by_user_id(1).await.unwrap().is_none());
        assert_eq!(
            db.invite_by_token("tokenP").await.unwrap().unwrap().used_by,
            None
        );

        // Принятие: имя из приглашения, поиск по обоим id.
        let mama = db
            .accept_parent_invite("tokenP", 1, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        assert_eq!(mama.name, "Мама Ивана");
        assert_eq!(mama.user_id, 1);
        assert!(mama.active);
        assert_eq!(db.parent_by_user_id(1).await.unwrap().unwrap().id, mama.id);
        assert_eq!(
            db.parent_by_id(mama.id).await.unwrap().unwrap().name,
            "Мама Ивана"
        );
        assert!(db.parent_by_id(999).await.unwrap().is_none());

        // Вторым по той же ссылке нельзя, и родителя не появляется.
        assert_eq!(
            db.accept_parent_invite("tokenP", 2, now)
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Used
        );
        assert!(db.parent_by_user_id(2).await.unwrap().is_none());

        // Просроченное не принимается и остаётся неиспользованным.
        db.create_invite(
            "tokenLate",
            "Папа",
            None,
            InviteKind::Parent,
            now,
            now + TimeDelta::hours(1),
        )
        .await
        .unwrap();
        assert_eq!(
            db.accept_parent_invite("tokenLate", 2, now + TimeDelta::hours(1))
                .await
                .unwrap()
                .unwrap_err(),
            InviteError::Expired
        );
        assert!(db.parent_by_user_id(2).await.unwrap().is_none());
        assert_eq!(
            db.invite_by_token("tokenLate").await.unwrap().unwrap().used_by,
            None
        );

        // Мягкое удаление: пропадает из списка, повторное — false.
        assert!(db.deactivate_parent(1).await.unwrap());
        assert!(!db.deactivate_parent(1).await.unwrap());
        assert!(!db.parent_by_user_id(1).await.unwrap().unwrap().active);
        assert!(db.active_parents().await.unwrap().is_empty());

        // Реактивация новым приглашением: тот же id, новое имя.
        db.create_invite(
            "tokenAgain",
            "Мама Ивана Петрова",
            None,
            InviteKind::Parent,
            now,
            week,
        )
        .await
        .unwrap();
        let back = db
            .accept_parent_invite("tokenAgain", 1, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        assert_eq!(back.id, mama.id);
        assert_eq!(back.name, "Мама Ивана Петрова");
        assert!(back.active);
        assert_eq!(db.active_parents().await.unwrap().len(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_parent_created_with_negative_id() {
        let (db, path) = open_web("parent-create").await;
        // Положительный Telegram id не сдвигает последовательность синтетических id.
        db.upsert_user(&user(100, Some("ivan"), "Иван"))
            .await
            .unwrap();

        // Общая последовательность с веб-учениками: сначала -1, затем -2.
        let ws = db
            .create_web_student("Маша", None, "89991112233")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ws.student.user_id, -1);

        let wp = db
            .create_web_parent("Мама", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(wp.parent.user_id, -2);
        assert!(wp.parent.active);
        assert_eq!(wp.parent.name, "Мама");
        assert_eq!(wp.login, "79991234567");
        assert_eq!(wp.password.len(), 10);

        let u = db.user_by_id(-2).await.unwrap().unwrap();
        assert_eq!(u.username, None);
        assert_eq!(u.name, "Мама");

        let (id, hash, _) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(id, -2);
        assert!(web_account::verify_password(&wp.password, &hash));
        assert_eq!(
            db.login_by_user_id(-2).await.unwrap().as_deref(),
            Some("79991234567")
        );
        assert_eq!(
            db.parent_by_user_id(-2).await.unwrap().unwrap().id,
            wp.parent.id
        );
        assert!(
            db.active_parents()
                .await
                .unwrap()
                .iter()
                .any(|p| p.name == "Мама")
        );

        let second = db
            .create_web_parent("Папа", "89991234568")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.parent.user_id, -3);

        // Сброс пароля — общий механизм с веб-учениками.
        let new = db.reset_web_password(-2).await.unwrap().unwrap();
        assert_ne!(new, wp.password);
        let (_, hash, _) = db
            .web_account_by_login("79991234567")
            .await
            .unwrap()
            .unwrap();
        assert!(web_account::verify_password(&new, &hash));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn web_parent_refusals_leave_no_rows() {
        let (db, path) = open_web("parent-refusals").await;

        let bad = db.create_web_parent("Мама", "123").await.unwrap();
        assert_eq!(bad.unwrap_err(), WebAccountError::BadPhone);
        assert!(db.users().await.unwrap().is_empty());
        assert!(db.active_parents().await.unwrap().is_empty());

        db.create_web_parent("Мама", "+7 (999) 123-45-67")
            .await
            .unwrap()
            .unwrap();
        // Тот же номер в другом формате: логин занят, откат не оставляет строк.
        let taken = db
            .create_web_parent("Другая", "8 (999) 123-45-67")
            .await
            .unwrap();
        assert_eq!(taken.unwrap_err(), WebAccountError::LoginTaken);
        assert_eq!(db.users().await.unwrap().len(), 1);
        assert_eq!(db.active_parents().await.unwrap().len(), 1);

        // Логин общий с веб-учениками.
        db.create_web_student("Маша", None, "89991112233")
            .await
            .unwrap()
            .unwrap();
        let taken = db
            .create_web_parent("Ещё", "8 (999) 111-22-33")
            .await
            .unwrap();
        assert_eq!(taken.unwrap_err(), WebAccountError::LoginTaken);
        assert_eq!(db.users().await.unwrap().len(), 2);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn parent_children_links() {
        use chrono::{SubsecRound, TimeDelta};

        let (db, path) = parent_db("links").await;
        let now = Utc::now().trunc_subsecs(0);
        let week = now + TimeDelta::days(7);
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let petr = pupil(&db, 3, "Пётр").await;

        db.upsert_user(&user(10, None, "Мама")).await.unwrap();
        db.upsert_user(&user(11, None, "Папа")).await.unwrap();
        db.create_invite("mama", "Мама", None, InviteKind::Parent, now, week)
            .await
            .unwrap();
        db.create_invite("papa", "Папа", None, InviteKind::Parent, now, week)
            .await
            .unwrap();
        let mama = db
            .accept_parent_invite("mama", 10, now)
            .await
            .unwrap()
            .unwrap()
            .value;
        let papa = db
            .accept_parent_invite("papa", 11, now)
            .await
            .unwrap()
            .unwrap()
            .value;

        assert!(db.children_of_parent(mama.id).await.unwrap().is_empty());
        assert!(db.parents_of_student(ivan.id).await.unwrap().is_empty());

        // Привязка идемпотентна; у ученика может быть несколько родителей.
        db.link_child(mama.id, ivan.id).await.unwrap();
        db.link_child(mama.id, ivan.id).await.unwrap();
        db.link_child(mama.id, maria.id).await.unwrap();
        db.link_child(papa.id, ivan.id).await.unwrap();

        let names: Vec<_> = db
            .children_of_parent(mama.id)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["Иван", "Мария"]);
        assert_eq!(db.parents_of_student(ivan.id).await.unwrap(), vec![10, 11]);
        assert_eq!(db.parents_of_student(maria.id).await.unwrap(), vec![10]);
        assert!(db.parents_of_student(petr.id).await.unwrap().is_empty());

        // Только активные ученики.
        db.deactivate_student(maria.user_id).await.unwrap();
        let names: Vec<_> = db
            .children_of_parent(mama.id)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["Иван"]);

        // Отвязка идемпотентна.
        db.unlink_child(mama.id, ivan.id).await.unwrap();
        db.unlink_child(mama.id, ivan.id).await.unwrap();
        assert_eq!(db.parents_of_student(ivan.id).await.unwrap(), vec![11]);

        // Неактивный родитель не получатель.
        db.deactivate_parent(11).await.unwrap();
        assert!(db.parents_of_student(ivan.id).await.unwrap().is_empty());

        // Несуществующие id отсекает внешний ключ.
        assert!(db.link_child(999, ivan.id).await.is_err());
        assert!(db.link_child(mama.id, 999).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attendance_column_in_all_lesson_reads() {
        let (db, path) = parent_db("attendance").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();

        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let sid = series[0].series_id.unwrap();
        let Booking::Added(group) = db
            .add_lessons(Who::Group(g.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        // До отметок все шесть выдач LessonDetails дают None.
        assert_eq!(
            db.lesson(series[0].id).await.unwrap().unwrap().attendance,
            None
        );
        for lessons in [
            db.lessons_between(at(9, 10).start, at(16, 17).start)
                .await
                .unwrap(),
            db.student_lessons_from(ivan.id, at(0, 1).start)
                .await
                .unwrap(),
            db.series_lessons_from(sid, at(0, 1).start).await.unwrap(),
            db.target_lessons_from(Who::Student(ivan.id), at(0, 1).start)
                .await
                .unwrap(),
            db.target_lessons_from(Who::Group(g.id), at(0, 1).start)
                .await
                .unwrap(),
        ] {
            assert!(lessons.iter().all(|l| l.attendance.is_none()));
        }

        // Отметки raw SQL: метод set_attendance появится в следующей задаче.
        sqlx::query("UPDATE lessons SET attendance = 'attended' WHERE id = ?")
            .bind(series[0].id)
            .execute(&db.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE lessons SET attendance = 'absent' WHERE id = ?")
            .bind(group[0].id)
            .execute(&db.pool)
            .await
            .unwrap();

        assert_eq!(
            db.lesson(series[0].id).await.unwrap().unwrap().attendance,
            Some(Attendance::Attended)
        );
        assert_eq!(
            db.lesson(group[0].id).await.unwrap().unwrap().attendance,
            Some(Attendance::Absent)
        );

        let week = db
            .lessons_between(at(9, 10).start, at(16, 17).start)
            .await
            .unwrap();
        let marks: Vec<_> = week.iter().map(|l| l.attendance).collect();
        assert_eq!(
            marks,
            [Some(Attendance::Attended), None, Some(Attendance::Absent)]
        );

        let mine = db
            .student_lessons_from(ivan.id, at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(mine.len(), 3);
        let marks: Vec<_> = mine.iter().map(|l| l.attendance).collect();
        assert_eq!(
            marks,
            [Some(Attendance::Attended), None, Some(Attendance::Absent)]
        );

        let s = db.series_lessons_from(sid, at(0, 1).start).await.unwrap();
        let marks: Vec<_> = s.iter().map(|l| l.attendance).collect();
        assert_eq!(marks, [Some(Attendance::Attended), None]);

        let t = db
            .target_lessons_from(Who::Student(ivan.id), at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].attendance, Some(Attendance::Attended));
        let t = db
            .target_lessons_from(Who::Group(g.id), at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].attendance, Some(Attendance::Absent));

        // CHECK: неизвестная отметка не сохраняется.
        let bad = sqlx::query("UPDATE lessons SET attendance = 'late' WHERE id = ?")
            .bind(series[0].id)
            .execute(&db.pool)
            .await;
        assert!(bad.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_due_in_all_lesson_reads() {
        let (db, path) = parent_db("hw-due-reads").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();

        let Booking::Added(series) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let sid = series[0].series_id.unwrap();
        let Booking::Added(group) = db
            .add_lessons(Who::Group(g.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };

        // До установки срока все шесть выдач LessonDetails дают None.
        assert_eq!(
            db.lesson(series[0].id).await.unwrap().unwrap().homework_due,
            None
        );
        for lessons in [
            db.lessons_between(at(9, 10).start, at(16, 17).start)
                .await
                .unwrap(),
            db.student_lessons_from(ivan.id, at(0, 1).start)
                .await
                .unwrap(),
            db.series_lessons_from(sid, at(0, 1).start).await.unwrap(),
            db.target_lessons_from(Who::Student(ivan.id), at(0, 1).start)
                .await
                .unwrap(),
            db.target_lessons_from(Who::Group(g.id), at(0, 1).start)
                .await
                .unwrap(),
        ] {
            assert!(lessons.iter().all(|l| l.homework_due.is_none()));
        }

        let due = at(16, 17).start;
        assert!(db.set_homework_due(series[0].id, Some(due)).await.unwrap());
        assert_eq!(
            db.lesson(series[0].id).await.unwrap().unwrap().homework_due,
            Some(due)
        );

        let week = db
            .lessons_between(at(9, 10).start, at(16, 17).start)
            .await
            .unwrap();
        let dues: Vec<_> = week.iter().map(|l| l.homework_due).collect();
        assert_eq!(dues, [Some(due), None, None]);

        let mine = db
            .student_lessons_from(ivan.id, at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(mine.len(), 3);
        let dues: Vec<_> = mine.iter().map(|l| l.homework_due).collect();
        assert_eq!(dues, [Some(due), None, None]);

        let s = db.series_lessons_from(sid, at(0, 1).start).await.unwrap();
        let dues: Vec<_> = s.iter().map(|l| l.homework_due).collect();
        assert_eq!(dues, [Some(due), None]);

        let t = db
            .target_lessons_from(Who::Student(ivan.id), at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t[0].homework_due, Some(due));

        // Срок группового урока виден в выдаче группы.
        let group_due = at(18, 19).start;
        assert!(db.set_homework_due(group[0].id, Some(group_due)).await.unwrap());
        let t = db
            .target_lessons_from(Who::Group(g.id), at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].homework_due, Some(group_due));

        // Снятие срока возвращает None.
        assert!(db.set_homework_due(series[0].id, None).await.unwrap());
        assert_eq!(
            db.lesson(series[0].id).await.unwrap().unwrap().homework_due,
            None
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_submissions_crud() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-submissions").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), None);
        db.mark_submitted(lesson_id, ivan.id, now).await.unwrap();
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), Some(now));

        // Повторное «Готово» обновляет время, а не плодит строки.
        let later = now + TimeDelta::minutes(5);
        db.mark_submitted(lesson_id, ivan.id, later).await.unwrap();
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), Some(later));
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);

        db.clear_submission(lesson_id, ivan.id).await.unwrap();
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), None);
        db.clear_submission(lesson_id, ivan.id).await.unwrap();

        // Внешние ключи: несуществующие ученик и урок не принимаются.
        assert!(db.mark_submitted(lesson_id, 999, now).await.is_err());
        assert!(db.mark_submitted(999, ivan.id, now).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn board_submission_is_insert_only() {
        use chrono::TimeZone;

        let (db, path) = test_db("board-submission").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        // Счётчик «на доске» видит только задание на доске, общий — и его.
        assert_eq!(db.board_homework_count(lesson_id).await.unwrap(), 0);
        db.add_homework(
            lesson_id,
            MaterialKind::Board,
            None,
            Some("Сделать на доске"),
            now,
        )
        .await
        .unwrap();
        assert_eq!(db.board_homework_count(lesson_id).await.unwrap(), 1);
        assert_eq!(db.homework_count(lesson_id).await.unwrap(), 1);
        db.add_homework(lesson_id, MaterialKind::Text, None, Some("Читать"), now)
            .await
            .unwrap();
        assert_eq!(db.board_homework_count(lesson_id).await.unwrap(), 1);
        assert_eq!(db.homework_count(lesson_id).await.unwrap(), 2);

        // Первая отметка пишется, повторная — нет, время не меняется.
        assert!(
            db.mark_submitted_once(lesson_id, ivan.id, now)
                .await
                .unwrap()
        );
        let later = now + TimeDelta::minutes(5);
        assert!(
            !db.mark_submitted_once(lesson_id, ivan.id, later)
                .await
                .unwrap()
        );
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), Some(now));
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);

        // Без задания на доске вставка не проходит, даже если урок и ученик те же.
        let Booking::Added(other) = db
            .add_lessons(Who::Student(ivan.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let plain = other[0].id;
        db.add_homework(plain, MaterialKind::Text, None, Some("Читать"), now)
            .await
            .unwrap();
        assert!(!db.mark_submitted_once(plain, ivan.id, later).await.unwrap());
        assert_eq!(db.submission(plain, ivan.id).await.unwrap(), None);

        // Чужой ученик урок не получает и отметку не пишет.
        let petr = pupil(&db, 2, "Пётр").await;
        assert!(!db.mark_submitted_once(lesson_id, petr.id, later).await.unwrap());
        assert_eq!(db.submission(lesson_id, petr.id).await.unwrap(), None);

        // Отменённый урок: вставка не проходит, даже если строки ещё нет.
        db.clear_submission(lesson_id, ivan.id).await.unwrap();
        db.cancel_lesson(lesson_id).await.unwrap();
        assert!(!db.mark_submitted_once(lesson_id, ivan.id, later).await.unwrap());
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn work_submission_is_insert_only() {
        use chrono::TimeZone;

        let (db, path) = test_db("work-submission").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        // Работа сдаётся без задания на доске: первая отметка пишется.
        db.add_homework(lesson_id, MaterialKind::Text, None, Some("Читать"), now)
            .await
            .unwrap();
        assert!(
            db.mark_work_submitted_once(lesson_id, ivan.id, now)
                .await
                .unwrap()
        );
        let later = now + TimeDelta::minutes(5);
        assert!(
            !db.mark_work_submitted_once(lesson_id, ivan.id, later)
                .await
                .unwrap()
        );
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), Some(now));

        // Чужой ученик отметку не пишет.
        let petr = pupil(&db, 2, "Пётр").await;
        assert!(
            !db.mark_work_submitted_once(lesson_id, petr.id, later)
                .await
                .unwrap()
        );
        assert_eq!(db.submission(lesson_id, petr.id).await.unwrap(), None);

        // Отменённый урок: вставка не проходит, даже если строки ещё нет.
        db.clear_submission(lesson_id, ivan.id).await.unwrap();
        db.cancel_lesson(lesson_id).await.unwrap();
        assert!(
            !db.mark_work_submitted_once(lesson_id, ivan.id, later)
                .await
                .unwrap()
        );
        assert_eq!(db.submission(lesson_id, ivan.id).await.unwrap(), None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_access_is_scoped_to_owner() {
        let (db, path) = test_db("lesson-scope").await;
        let ivan = pupil(&db, 1, "Иван").await;
        db.bootstrap_owner(1).await.unwrap();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let id = lessons[0].id;

        // Урок получает владельца разрешённого кабинета.
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM lessons WHERE id = ?")
            .bind(id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));

        // Строка без владельца под активным кабинетом не видна ни общему
        // дескриптору с единственным кабинетом, ни самому кабинету.
        sqlx::query("UPDATE lessons SET owner_id = NULL WHERE id = ?")
            .bind(id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(!db.can_manage_lesson(id).await.unwrap());
        assert!(!db.scoped(1).can_manage_lesson(id).await.unwrap());
        assert!(!db.scoped(99).can_manage_lesson(id).await.unwrap());
        sqlx::query("UPDATE lessons SET owner_id = 1 WHERE id = ?")
            .bind(id)
            .execute(&db.pool)
            .await
            .unwrap();

        // Новый урок кабинета получает владельца при вставке, даже если ученик
        // ещё без владельца: иначе при втором кабинете он стал бы недоступен.
        let Booking::Added(owned) = db
            .scoped(1)
            .add_lessons(Who::Student(ivan.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let owned_id = owned[0].id;
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM lessons WHERE id = ?")
                .bind(owned_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));

        // Общий дескриптор берёт владельца цели: урок не отрывается от кабинета
        // ученика, даже если запись идёт из другого места.
        sqlx::query("UPDATE students SET owner_id = 1 WHERE id = ?")
            .bind(ivan.id)
            .execute(&db.pool)
            .await
            .unwrap();
        let Booking::Added(from_target) = db
            .add_lessons(Who::Student(ivan.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let target_id = from_target[0].id;
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM lessons WHERE id = ?")
                .bind(target_id)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));

        // Строку с владельцем видит только её кабинет.
        sqlx::query("UPDATE lessons SET owner_id = 1 WHERE id = ?")
            .bind(id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(db.scoped(1).can_manage_lesson(id).await.unwrap());
        assert!(!db.scoped(99).can_manage_lesson(id).await.unwrap());

        // Два активных кабинета: строку без владельца больше нельзя угадать, а
        // общий дескриптор не может выбрать кабинет.
        db.upsert_user(&user(2, None, "Второй")).await.unwrap();
        let now = Utc::now();
        sqlx::query(
            "INSERT INTO tutors (id, name, status, created_at, activated_at)
             VALUES (2, 'Второй', 'active', ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query("UPDATE lessons SET owner_id = NULL WHERE id = ?")
            .bind(id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(!db.scoped(1).can_manage_lesson(id).await.unwrap());
        assert!(!db.scoped(2).can_manage_lesson(id).await.unwrap());
        let err = db.can_manage_lesson(id).await.unwrap_err().to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");
        // Уроки с явным владельцем остаются доступны только своему кабинету.
        assert!(db.scoped(1).can_manage_lesson(owned_id).await.unwrap());
        assert!(!db.scoped(2).can_manage_lesson(owned_id).await.unwrap());
        assert!(db.scoped(1).can_manage_lesson(target_id).await.unwrap());
        assert!(!db.scoped(2).can_manage_lesson(target_id).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lessons_are_scoped_to_owner() {
        let (db, path) = test_db("lessons-scoped").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();

        // Один и тот же слот у разных кабинетов не конфликтует.
        let Booking::Added(own) = db
            .scoped(1)
            .add_lessons(Who::Student(s1), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let l1 = own[0].id;
        let Booking::Added(foreign) = db
            .scoped(2)
            .add_lessons(Who::Student(s2), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("второй кабинет пишет тот же слот независимо");
        };
        let l2 = foreign[0].id;
        let Booking::Added(series) = db
            .scoped(2)
            .add_lessons(Who::Student(s2), &[at(12, 13), at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let series2 = series[0].series_id.unwrap();
        let l3 = series[0].id;

        // Чужой урок не читается и не меняется.
        assert!(db.scoped(1).lesson(l2).await.unwrap().is_none());
        assert_eq!(
            db.scoped(1)
                .upcoming_lessons(at(9, 10).start, at(16, 17).start)
                .await
                .unwrap()
                .iter()
                .map(|l| l.lesson_id)
                .collect::<Vec<_>>(),
            [l1]
        );
        assert_eq!(
            db.scoped(1)
                .lessons_between(at(9, 10).start, at(16, 17).start)
                .await
                .unwrap()
                .iter()
                .map(|l| l.id)
                .collect::<Vec<_>>(),
            [l1]
        );
        assert!(db
            .scoped(1)
            .student_lessons_from(s2, at(0, 1).start)
            .await
            .unwrap()
            .is_empty());
        assert!(db
            .scoped(1)
            .target_lessons_from(Who::Student(s2), at(0, 1).start)
            .await
            .unwrap()
            .is_empty());
        assert!(db.scoped(1).lesson_recipients(l2).await.unwrap().is_empty());
        assert!(!db.scoped(1).cancel_lesson(l2).await.unwrap());
        assert!(!db
            .scoped(1)
            .set_attendance(l2, Some(Attendance::Attended))
            .await
            .unwrap());

        // Слот 12–13 у первого кабинета свободен: отказ даёт владелец, не конфликт.
        assert_eq!(
            db.scoped(1)
                .move_lessons(
                    &[LessonMove { lesson_id: l3, from: at(12, 13).start, to: at(22, 23) }],
                    &[],
                )
                .await
                .unwrap(),
            Moving::Stale
        );
        assert_eq!(
            db.scoped(1)
                .set_lesson_ends(&[LessonEnd {
                    lesson_id: l3,
                    starts_at: at(12, 13).start,
                    old_end: at(12, 13).end,
                    new_end: at(12, 13).end + TimeDelta::minutes(30),
                }])
                .await
                .unwrap(),
            Moving::Stale
        );
        assert!(db
            .scoped(1)
            .cancel_series(series2, at(0, 1).start)
            .await
            .unwrap()
            .is_empty());

        // Общий дескриптор при двух кабинетах отказывается выбирать кабинет.
        let err = db
            .upcoming_lessons(at(0, 1).start, at(16, 17).start)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Урок, связанный с учеником или группой другого кабинета, не отдаёт ни
    /// своей строки, ни имени и ссылок чужой карточки: соединения и связки
    /// ограничены владельцем урока.
    #[tokio::test]
    async fn lesson_reads_ignore_foreign_targets() {
        let (db, path) = test_db("lessons-foreign-target").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO groups (id, name, owner_id) VALUES (100, 'Своя', 1), (200, 'Чужая', 2)",
        )
        .execute(&db.pool)
        .await
        .unwrap();

        // Два урока своего кабинета со ссылками на чужие карточки.
        for (id, student, group, slot) in [
            (1000_i64, Some(s2), None, at(10, 11)),
            (2000, None, Some(200_i64), at(12, 13)),
        ] {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, group_id, starts_at, ends_at, status, owner_id)
                 VALUES (?, ?, ?, ?, ?, 'active', 1)",
            )
            .bind(id)
            .bind(student)
            .bind(group)
            .bind(slot.start)
            .bind(slot.end)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        // Свои уроки: ученику и группе; в чужую группу этот же ученик попал
        // строкой связки чужого владельца.
        let Booking::Added(local) = db
            .scoped(1)
            .add_lessons(Who::Student(s1), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let local = local[0].id;
        let Booking::Added(group) = db
            .scoped(1)
            .add_lessons(Who::Group(100), &[at(16, 17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let group = group[0].id;
        sqlx::query(
            "INSERT INTO group_members (group_id, student_id, owner_id)
             VALUES (100, ?, 1), (200, ?, 2)",
        )
        .bind(s1)
        .bind(s1)
        .execute(&db.pool)
        .await
        .unwrap();

        // Чужая карточка не даёт ни строки урока, ни подписи/ссылки.
        assert!(db.scoped(1).lesson(1000).await.unwrap().is_none());
        assert!(db.scoped(1).lesson(2000).await.unwrap().is_none());
        assert_eq!(
            db.scoped(1)
                .lessons_between(at(0, 1).start, at(22, 23).start)
                .await
                .unwrap()
                .iter()
                .map(|lesson| lesson.id)
                .collect::<Vec<_>>(),
            [local, group]
        );
        assert_eq!(
            db.scoped(1)
                .upcoming_lessons(at(0, 1).start, at(22, 23).start)
                .await
                .unwrap()
                .iter()
                .map(|lesson| lesson.lesson_id)
                .collect::<Vec<_>>(),
            [local, group]
        );
        // Получатели строятся только по связке владельца урока: локальный
        // ученик в чужой группе не становится получателем чужого урока.
        assert!(db.scoped(1).lesson_recipients(2000).await.unwrap().is_empty());
        assert_eq!(db.scoped(1).lesson_recipients(group).await.unwrap(), [10]);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Связка группы разрешает чтение и сдачу, только когда оба её конца
    /// принадлежат владельцу урока: строка с чужим учеником или чужой группой
    /// не открывает ни уроки ученика, ни получателей, ни сдачу на доске.
    #[tokio::test]
    async fn group_memberships_need_both_owned_endpoints() {
        let (db, path) = test_db("membership-both-ends").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO groups (id, name, owner_id) VALUES (100, 'Своя', 1), (200, 'Чужая', 2)",
        )
        .execute(&db.pool)
        .await
        .unwrap();
        for (id, group, series, slot) in [
            (1000_i64, 100_i64, 7_i64, at(10, 11)),
            (2000, 200, 8, at(12, 13)),
        ] {
            sqlx::query(
                "INSERT INTO lessons
                     (id, group_id, starts_at, ends_at, series_id, status, owner_id)
                 VALUES (?, ?, ?, ?, ?, 'active', 1)",
            )
            .bind(id)
            .bind(group)
            .bind(slot.start)
            .bind(slot.end)
            .bind(series)
            .execute(&db.pool)
            .await
            .unwrap();
            db.scoped(1)
                .add_homework(id, MaterialKind::Board, None, Some("Доска"), slot.start)
                .await
                .unwrap();
        }
        // Чужой ученик в своей группе и свой ученик в чужой группе; владелец
        // обеих строк — кабинет 1, поэтому одного `owner_id` связки мало.
        sqlx::query(
            "INSERT INTO group_members (group_id, student_id, owner_id)
             VALUES (100, ?, 1), (200, ?, 1)",
        )
        .bind(s2)
        .bind(s1)
        .execute(&db.pool)
        .await
        .unwrap();

        // Чужой конец-ученик не открывает уроки и серии своего кабинета.
        assert!(
            db.scoped(1)
                .student_lessons_from(s2, at(0, 1).start)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(db.scoped(1).student_series(s2).await.unwrap().is_empty());

        // Чужой конец-группа не делает своего ученика получателем урока.
        assert!(db.scoped(1).lesson_recipients(2000).await.unwrap().is_empty());
        assert!(db.scoped(1).homework_status(2000).await.unwrap().is_empty());
        // И не открывает сдачу на доске.
        assert!(
            !db.scoped(1)
                .mark_submitted_once(2000, s1, at(12, 13).start)
                .await
                .unwrap()
        );
        let submitted: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions WHERE lesson_id = 2000")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(submitted, 0);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Если хотя бы одна строка `regroup` не обновилась (чужой кабинет или
    /// исчезнувший урок), весь перенос откатывается как `Stale`: серия не
    /// остаётся наполовину перестроенной.
    #[tokio::test]
    async fn move_lessons_regroup_failure_aborts_the_move() {
        let (db, path) = test_db("move-regroup-stale").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let Booking::Added(own) = db
            .scoped(1)
            .add_lessons(Who::Student(s1), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let own = own[0].id;
        let Booking::Added(foreign) = db
            .scoped(2)
            .add_lessons(Who::Student(s2), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("чужой кабинет пишет свой урок");
        };
        let foreign = foreign[0].id;

        assert_eq!(
            db.scoped(1)
                .move_lessons(
                    &[LessonMove { lesson_id: own, from: at(10, 11).start, to: at(20, 21) }],
                    &[(foreign, Some(7))],
                )
                .await
                .unwrap(),
            Moving::Stale
        );
        // Перенос собственного урока откатился вместе с чужой строкой regroup.
        let start: DateTime<Utc> =
            sqlx::query_scalar("SELECT starts_at FROM lessons WHERE id = ?")
                .bind(own)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(start, at(10, 11).start);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_reminders_are_scoped_to_owner() {
        let (db, path) = test_db("reminders-scoped").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let l1: i64 = sqlx::query_scalar(
            "INSERT INTO lessons (student_id, starts_at, ends_at, owner_id)
             VALUES (?, ?, ?, 1) RETURNING id",
        )
        .bind(s1)
        .bind(at(10, 11).start)
        .bind(at(10, 11).end)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        let l2: i64 = sqlx::query_scalar(
            "INSERT INTO lessons (student_id, starts_at, ends_at, owner_id)
             VALUES (?, ?, ?, 2) RETURNING id",
        )
        .bind(s2)
        .bind(at(12, 13).start)
        .bind(at(12, 13).end)
        .fetch_one(&db.pool)
        .await
        .unwrap();

        // Чужой урок не получает отметки.
        let err = db.scoped(1).mark_reminded(l2, 30).await.unwrap_err().to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        let foreign_marks: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM reminders_sent WHERE lesson_id = ?")
                .bind(l2)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(foreign_marks, 0);

        // Своя отметка пишет владельца и видна в своём списке.
        db.scoped(1).mark_reminded(l1, 30).await.unwrap();
        let (lesson_id, owner): (i64, Option<i64>) = sqlx::query_as(
            "SELECT lesson_id, owner_id FROM reminders_sent WHERE lesson_id = ?",
        )
        .bind(l1)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(lesson_id, l1);
        assert_eq!(owner, Some(1));
        let upcoming = db
            .scoped(1)
            .upcoming_lessons(at(0, 1).start, at(13, 14).start)
            .await
            .unwrap();
        assert_eq!(upcoming.len(), 1);
        assert_eq!(upcoming[0].lesson_id, l1);
        assert_eq!(upcoming[0].sent_min, Some(30));

        // Второй кабинет отмечает свой урок и получает своего владельца.
        db.scoped(2).mark_reminded(l2, 30).await.unwrap();
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM reminders_sent WHERE lesson_id = ?")
                .bind(l2)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(2));

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn scoped_booking_rejects_foreign_target() {
        let (db, path) = test_db("foreign-booking").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let own: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let foreign: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let foreign_group: i64 =
            sqlx::query_scalar("INSERT INTO groups (name, owner_id) VALUES ('Чужая', 2) RETURNING id")
                .fetch_one(&db.pool)
                .await
                .unwrap();

        // Свой ученик по-прежнему записывается, урок получает владельца кабинета.
        let Booking::Added(lessons) = db
            .scoped(1)
            .add_lessons(Who::Student(own), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM lessons WHERE id = ?")
            .bind(lessons[0].id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(1));

        // Чужой ученик и чужая группа отвергаются до вставки.
        let lessons_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM lessons")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        for who in [Who::Student(foreign), Who::Group(foreign_group)] {
            let err = db
                .scoped(1)
                .add_lessons(who, &[at(12, 13)])
                .await
                .unwrap_err();
            assert!(err.to_string().contains("другого кабинета"), "{err}");
        }
        let lessons_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM lessons")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(lessons_after, lessons_before);

        // Кабинет записывает своему ученику и получает владельца кабинета.
        let Booking::Added(system) = db
            .scoped(2)
            .add_lessons(Who::Student(foreign), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let owner: Option<i64> = sqlx::query_scalar("SELECT owner_id FROM lessons WHERE id = ?")
            .bind(system[0].id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(owner, Some(2));

        // Общий дескриптор при двух кабинетах кабинет не угадывает.
        let err = db
            .add_lessons(Who::Student(foreign), &[at(16, 17)])
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("несколько кабинетов"), "{err}");

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_due_set_and_marks_reset() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-due-reset").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l0, l1) = (lessons[0].id, lessons[1].id);
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let due = now + TimeDelta::hours(2);
        let other_due = now + TimeDelta::hours(5);

        assert!(db.set_homework_due(l0, Some(due)).await.unwrap());
        assert!(!db.set_homework_due(999, Some(due)).await.unwrap());

        // Отметки напоминаний и просрочки на обоих уроках.
        db.mark_homework_reminded(l0, ivan.id, 24).await.unwrap();
        db.mark_homework_reminded(l0, ivan.id, 3).await.unwrap();
        assert!(db.mark_homework_overdue(l0, now).await.unwrap());
        db.mark_homework_reminded(l1, ivan.id, 24).await.unwrap();
        assert!(db.mark_homework_overdue(l1, now).await.unwrap());

        // Смена срока стирает отметки только этого урока.
        assert!(db.set_homework_due(l0, Some(other_due)).await.unwrap());
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM homework_reminders_sent WHERE lesson_id = ?",
        )
        .bind(l0)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 0);
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM homework_overdue_sent WHERE lesson_id = ?",
        )
        .bind(l0)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 0);
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM homework_reminders_sent WHERE lesson_id = ?",
        )
        .bind(l1)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 1);
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM homework_overdue_sent WHERE lesson_id = ?",
        )
        .bind(l1)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 1);
        assert_eq!(
            db.lesson(l0).await.unwrap().unwrap().homework_due,
            Some(other_due)
        );

        // Снятие срока обнуляет столбец.
        assert!(db.set_homework_due(l0, None).await.unwrap());
        assert_eq!(db.lesson(l0).await.unwrap().unwrap().homework_due, None);

        // Отмену урока база не проверяет: это делает сервис.
        db.cancel_lesson(l1).await.unwrap();
        assert!(db.set_homework_due(l1, Some(due)).await.unwrap());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_status_recipients() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-status").await;
        let maria = pupil(&db, 1, "Мария").await;
        let ivan = pupil(&db, 2, "Иван").await;
        let petr = pupil(&db, 3, "Пётр").await;
        db.deactivate_student(3).await.unwrap();
        let g = db.upsert_group("Python").await.unwrap();
        for s in [&maria, &ivan, &petr] {
            db.toggle_member(g.id, s.id).await.unwrap();
        }
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        let Booking::Added(group) = db
            .add_lessons(Who::Group(g.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let status = db.homework_status(group[0].id).await.unwrap();
        let names: Vec<_> = status.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["Иван", "Мария"]);
        assert_eq!(status[0].student_id, ivan.id);
        assert_eq!(status[0].user_id, 2);
        assert_eq!(status[1].student_id, maria.id);
        assert_eq!(status[1].user_id, 1);
        assert!(status.iter().all(|r| r.submitted_at.is_none()));

        db.mark_submitted(group[0].id, ivan.id, now).await.unwrap();
        let status = db.homework_status(group[0].id).await.unwrap();
        assert_eq!(status[0].submitted_at, Some(now));
        assert_eq!(status[1].submitted_at, None);

        // Урок одного ученика: одна строка; несуществующий урок — пусто.
        let Booking::Added(one) = db
            .add_lessons(Who::Student(maria.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let status = db.homework_status(one[0].id).await.unwrap();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].student_id, maria.id);
        assert!(db.homework_status(999).await.unwrap().is_empty());

        // Веб-ученик (user_id < 0) тоже получает строку.
        let web = pupil(&db, -1, "Веб").await;
        let Booking::Added(web_lessons) = db
            .add_lessons(Who::Student(web.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let status = db.homework_status(web_lessons[0].id).await.unwrap();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].user_id, -1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_reminders_due_and_marks() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-remind").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let web = pupil(&db, -1, "Веб").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let soon_due = now + TimeDelta::hours(2);

        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[at(10, 11), at(12, 13), at(14, 15), at(16, 17), at(18, 19), at(20, 21)],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let overdue = lessons[0].id;
        let soon = lessons[1].id;
        let far = lessons[2].id;
        let no_hw = lessons[3].id;
        let no_due = lessons[4].id;
        let cancelled = lessons[5].id;
        for id in [overdue, soon, far, no_due, cancelled] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now)
                .await
                .unwrap();
        }
        db.set_homework_due(overdue, Some(now - TimeDelta::hours(1))).await.unwrap();
        db.set_homework_due(soon, Some(soon_due)).await.unwrap();
        db.set_homework_due(far, Some(now + TimeDelta::hours(30))).await.unwrap();
        db.set_homework_due(no_hw, Some(soon_due)).await.unwrap();
        db.set_homework_due(cancelled, Some(soon_due)).await.unwrap();
        db.cancel_lesson(cancelled).await.unwrap();

        // Окно включает просроченные; далёкий срок, урок без задания, урок без
        // срока и отменённый урок в выборку не попадают.
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [overdue, soon]);
        assert!(rows
            .iter()
            .all(|r| r.student_id == ivan.id && r.user_id == 1 && r.title == "Иван"));
        assert_eq!(rows[0].starts_at, at(10, 11).start);
        assert_eq!(rows[0].due, now - TimeDelta::hours(1));
        assert_eq!(rows[1].starts_at, at(12, 13).start);
        assert_eq!(rows[1].due, soon_due);
        assert!(rows.iter().all(|r| r.sent_hours.is_none()));

        // Отметки: повтор не ломает, sent_hours — самая близкая (MIN).
        db.mark_homework_reminded(soon, ivan.id, 24).await.unwrap();
        db.mark_homework_reminded(soon, ivan.id, 24).await.unwrap();
        db.mark_homework_reminded(soon, ivan.id, 3).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        let soon_row = rows.iter().find(|r| r.lesson_id == soon).unwrap();
        assert_eq!(soon_row.sent_hours, Some(3));

        // Сдача убирает урок из напоминаний.
        db.mark_submitted(soon, ivan.id, now).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [overdue]);

        // Урок Марии появляется; после деактивации исчезает. Веб-ученик остаётся.
        let Booking::Added(m) = db
            .add_lessons(Who::Student(maria.id), &[at(8, 9)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.add_homework(m[0].id, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(m[0].id, Some(soon_due)).await.unwrap();
        let Booking::Added(w) = db
            .add_lessons(Who::Student(web.id), &[at(6, 7)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.add_homework(w[0].id, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(w[0].id, Some(soon_due)).await.unwrap();

        // Групповой урок раскрывается в строку на каждого активного участника.
        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        db.toggle_member(g.id, maria.id).await.unwrap();
        let Booking::Added(gl) = db
            .add_lessons(Who::Group(g.id), &[at(22, 23)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        db.add_homework(gl[0].id, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.set_homework_due(gl[0].id, Some(soon_due)).await.unwrap();

        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert!(rows.iter().any(|r| r.lesson_id == m[0].id));
        let group_rows: Vec<_> = rows.iter().filter(|r| r.lesson_id == gl[0].id).collect();
        assert_eq!(group_rows.len(), 2);
        let users: Vec<_> = group_rows.iter().map(|r| r.user_id).collect();
        assert_eq!(users, [1, 2]);
        assert!(group_rows.iter().all(|r| r.title == "👥 Python"));

        db.deactivate_student(2).await.unwrap();
        let rows = db.homework_reminders_due(now, 24).await.unwrap();
        assert!(!rows.iter().any(|r| r.lesson_id == m[0].id));
        assert_eq!(rows.iter().filter(|r| r.lesson_id == gl[0].id).count(), 1);
        assert!(rows.iter().any(|r| r.lesson_id == w[0].id && r.user_id == -1));

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_overdue_due_and_marks() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-overdue").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let past = now - TimeDelta::hours(1);

        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        db.toggle_member(g.id, maria.id).await.unwrap();

        // A — групповой, просрочен, один из двух сдал; B — просрочен, сдан;
        // C — срок в будущем; D — без задания; E — отменённый.
        let Booking::Added(a) = db
            .add_lessons(Who::Group(g.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(b) = db
            .add_lessons(Who::Student(ivan.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(c) = db
            .add_lessons(Who::Student(ivan.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(d) = db
            .add_lessons(Who::Student(ivan.id), &[at(16, 17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let Booking::Added(e) = db
            .add_lessons(Who::Student(ivan.id), &[at(18, 19)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        for id in [a[0].id, b[0].id, c[0].id, e[0].id] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now)
                .await
                .unwrap();
        }
        db.set_homework_due(a[0].id, Some(past)).await.unwrap();
        db.set_homework_due(b[0].id, Some(past)).await.unwrap();
        db.set_homework_due(c[0].id, Some(now + TimeDelta::hours(1))).await.unwrap();
        db.set_homework_due(d[0].id, Some(past)).await.unwrap();
        db.set_homework_due(e[0].id, Some(past)).await.unwrap();
        db.cancel_lesson(e[0].id).await.unwrap();
        db.mark_submitted(a[0].id, ivan.id, now).await.unwrap();
        db.mark_submitted(b[0].id, ivan.id, now).await.unwrap();

        let rows = db.homework_overdue_due(now).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [a[0].id, b[0].id]);
        assert_eq!(rows[0].title, "👥 Python");
        assert_eq!(rows[0].starts_at, at(10, 11).start);
        assert_eq!(rows[0].due, past);
        assert_eq!(rows[0].not_submitted, 1);
        // Все сдали — строка всё равно есть, чтобы задача молча поставила отметку.
        assert_eq!(rows[1].not_submitted, 0);

        // Отметка: первая — true, повтор — false, урок уходит из выборки.
        assert!(db.mark_homework_overdue(a[0].id, now).await.unwrap());
        assert!(!db.mark_homework_overdue(a[0].id, now).await.unwrap());
        let rows = db.homework_overdue_due(now).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [b[0].id]);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn homework_lessons_and_due_between() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-overview").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[at(10, 11), at(12, 13), at(14, 15), at(16, 17), at(18, 19), at(20, 21)],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let no_due = lessons[0].id;
        let today = lessons[1].id;
        let overdue = lessons[2].id;
        let tomorrow = lessons[3].id;
        let cancelled = lessons[4].id;
        let no_hw = lessons[5].id;
        for id in [no_due, today, overdue, tomorrow, cancelled] {
            db.add_homework(id, MaterialKind::Text, None, Some("ДЗ"), now)
                .await
                .unwrap();
        }
        db.set_homework_due(today, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.set_homework_due(overdue, Some(now - TimeDelta::hours(2))).await.unwrap();
        db.set_homework_due(tomorrow, Some(now + TimeDelta::hours(26))).await.unwrap();
        db.set_homework_due(cancelled, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.set_homework_due(no_hw, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.cancel_lesson(cancelled).await.unwrap();

        // Обзор: без срока — в конце; отменённые и без задания не попадают.
        let rows = db.homework_lessons(30).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [overdue, today, tomorrow, no_due]);
        assert_eq!(rows[0].title, "Иван");
        assert_eq!(rows[0].starts_at, at(14, 15).start);
        assert_eq!(rows[0].due, Some(now - TimeDelta::hours(2)));
        assert_eq!(rows[3].due, None);
        let rows = db.homework_lessons(2).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [overdue, today]);

        // Сводка: срок сегодня или уже просрочен, без повторов.
        let day_from = Utc.with_ymd_and_hms(2026, 11, 3, 0, 0, 0).unwrap();
        let day_to = Utc.with_ymd_and_hms(2026, 11, 4, 0, 0, 0).unwrap();
        let rows = db.homework_due_between(day_from, day_to, now).await.unwrap();
        let ids: Vec<_> = rows.iter().map(|r| r.lesson_id).collect();
        assert_eq!(ids, [overdue, today]);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Жизненный цикл ДЗ (срок, сдача, статус, очистка) ограничен кабинетом:
    /// чужой урок нельзя читать, отмечать или очищать, свои вызовы пишут
    /// `owner_id` этого кабинета.
    #[tokio::test]
    async fn homework_lifecycle_is_scoped_to_owner() {
        let (db, path) = test_db("hw-lifecycle-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1 = db.scoped(1).student_by_user_id(10).await.unwrap().unwrap().id;
        let s2 = db.scoped(2).student_by_user_id(11).await.unwrap().unwrap().id;
        let now = at(10, 11).start;
        let due = now + TimeDelta::hours(2);
        let (l1, l2) = (100_i64, 200_i64);
        for (lesson, student, owner, start) in
            [(l1, s1, 1_i64, at(10, 11)), (l2, s2, 2_i64, at(12, 13))]
        {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
                 VALUES (?, ?, ?, ?, 'active', ?)",
            )
            .bind(lesson)
            .bind(student)
            .bind(start.start)
            .bind(start.end)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
        }
        db.scoped(1)
            .add_homework(l1, MaterialKind::Text, None, Some("ДЗ"), now)
            .await
            .unwrap();
        db.scoped(1)
            .add_homework(l1, MaterialKind::Board, None, Some("Доска"), now)
            .await
            .unwrap();
        db.scoped(2)
            .add_homework(l2, MaterialKind::Text, None, Some("Чужое ДЗ"), now)
            .await
            .unwrap();
        assert!(db.scoped(1).set_homework_due(l1, Some(due)).await.unwrap());
        assert!(db.scoped(2).set_homework_due(l2, Some(due)).await.unwrap());

        // Чужой урок выглядит пустым и не меняется.
        assert!(db.scoped(1).homework(l2).await.unwrap().is_empty());
        assert_eq!(db.scoped(1).homework_count(l2).await.unwrap(), 0);
        assert_eq!(db.scoped(1).board_homework_count(l2).await.unwrap(), 0);
        assert!(!db.scoped(1).set_homework_due(l2, Some(due)).await.unwrap());
        assert!(db.scoped(1).homework_status(l2).await.unwrap().is_empty());
        let err = db
            .scoped(1)
            .mark_submitted(l2, s2, now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        let foreign_submissions: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions WHERE lesson_id = ?")
                .bind(l2)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(foreign_submissions, 0);
        assert_eq!(db.scoped(1).submission(l2, s2).await.unwrap(), None);
        let err = db
            .scoped(1)
            .mark_submitted_once(l2, s2, now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        assert_eq!(db.scoped(1).clear_homework(l2).await.unwrap(), 0);

        // Свои чтения и записи работают и несут владельца.
        assert_eq!(db.scoped(1).homework(l1).await.unwrap().len(), 2);
        assert_eq!(db.scoped(1).homework_count(l1).await.unwrap(), 2);
        assert_eq!(db.scoped(1).board_homework_count(l1).await.unwrap(), 1);
        let status = db.scoped(1).homework_status(l1).await.unwrap();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].student_id, s1);
        assert!(db
            .scoped(1)
            .mark_submitted_once(l1, s1, now)
            .await
            .unwrap());
        let (submitted, owner): (Option<DateTime<Utc>>, Option<i64>) = sqlx::query_as(
            "SELECT submitted_at, owner_id FROM homework_submissions
             WHERE lesson_id = ? AND student_id = ?",
        )
        .bind(l1)
        .bind(s1)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(submitted, Some(now));
        assert_eq!(owner, Some(1));
        assert_eq!(db.scoped(1).submission(l1, s1).await.unwrap(), Some(now));
        assert_eq!(
            db.scoped(1)
                .homework_lessons(30)
                .await
                .unwrap()
                .iter()
                .map(|r| r.lesson_id)
                .collect::<Vec<_>>(),
            [l1]
        );
        assert_eq!(
            db.scoped(1)
                .homework_due_between(now, now + TimeDelta::hours(3), now)
                .await
                .unwrap()
                .iter()
                .map(|r| r.lesson_id)
                .collect::<Vec<_>>(),
            [l1]
        );
        assert_eq!(db.scoped(1).clear_homework(l1).await.unwrap(), 2);
        assert!(db.scoped(1).homework(l1).await.unwrap().is_empty());
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Сдача на доске проверяет владельца урока, задания и получателя в одной
    /// вставке: связка группы или задание другого кабинета не открывают запись.
    #[tokio::test]
    async fn board_submission_requires_same_owner_targets() {
        let (db, path) = test_db("hw-board-owner-links").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let now = at(10, 11).start;
        sqlx::query("INSERT INTO groups (id, name, owner_id) VALUES (200, 'Чужая', 2)")
            .execute(&db.pool)
            .await
            .unwrap();

        // Свой урок с чужой группой: задание своё, но получатель — только
        // через связку чужого владельца.
        sqlx::query(
            "INSERT INTO lessons (id, group_id, starts_at, ends_at, status, owner_id)
             VALUES (1000, 200, ?, ?, 'active', 1)",
        )
        .bind(now)
        .bind(at(10, 11).end)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO homework (lesson_id, kind, text, created_at, owner_id)
             VALUES (1000, 'board', 'Своя доска', ?, 1)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO group_members (group_id, student_id, owner_id) VALUES (200, ?, 2)",
        )
        .bind(s1)
        .execute(&db.pool)
        .await
        .unwrap();
        assert!(!db.scoped(1).mark_submitted_once(1000, s1, now).await.unwrap());
        assert!(db.scoped(1).lesson_recipients(1000).await.unwrap().is_empty());

        // Свой урок и свой получатель, но задание на доске принадлежит другому
        // кабинету: это не назначение для первого кабинета.
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (2000, ?, ?, ?, 'active', 1)",
        )
        .bind(s1)
        .bind(at(12, 13).start)
        .bind(at(12, 13).end)
        .execute(&db.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO homework (lesson_id, kind, text, created_at, owner_id)
             VALUES (2000, 'board', 'Чужая доска', ?, 2)",
        )
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        assert!(!db.scoped(1).mark_submitted_once(2000, s1, now).await.unwrap());

        let submitted: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions WHERE owner_id = 1")
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(submitted, 0);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Повтор сдачи — «уже отмечено», только если строка сдачи принадлежит этому
    /// кабинету. Строка с прежним владельцем (или без него) занимает глобальный
    /// ключ: это конфликт, а не успешный повтор.
    #[tokio::test]
    async fn board_submission_duplicate_of_another_owner_is_a_collision() {
        let (db, path) = test_db("board-duplicate-owner").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let now = at(10, 11).start;
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (1000, ?, ?, ?, 'active', 1)",
        )
        .bind(s1)
        .bind(now)
        .bind(at(10, 11).end)
        .execute(&db.pool)
        .await
        .unwrap();
        db.scoped(1)
            .add_homework(1000, MaterialKind::Board, None, Some("Доска"), now)
            .await
            .unwrap();
        // Строка прежнего писателя без владельца занимает глобальный ключ.
        sqlx::query(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at, owner_id)
             VALUES (1000, ?, ?, NULL)",
        )
        .bind(s1)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();

        let err = db
            .scoped(1)
            .mark_submitted_once(1000, s1, now + TimeDelta::minutes(1))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("другому кабинету"), "{err}");

        // Когда строка принадлежит кабинету, повтор остаётся «уже отмечено».
        sqlx::query("UPDATE homework_submissions SET owner_id = 1 WHERE lesson_id = 1000")
            .execute(&db.pool)
            .await
            .unwrap();
        assert!(
            !db.scoped(1)
                .mark_submitted_once(1000, s1, now + TimeDelta::minutes(2))
                .await
                .unwrap()
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Строка сдачи прежнего владельца становится конфликтом только когда сдача
    /// иначе проходит. Отменённый урок, урок без задания на доске и ученик не из
    /// получателей дают обычный `false`, а чужой урок — обычный отказ.
    #[tokio::test]
    async fn board_submission_ineligible_does_not_collide_with_stale_row() {
        let (db, path) = test_db("board-stale-ineligible").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        seed_student_row(&db, 12, Some(1), true).await;
        let s1: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 10")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s2: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 11")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let s3: i64 = sqlx::query_scalar("SELECT id FROM students WHERE user_id = 12")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        let now = at(10, 11).start;

        // Отменённый урок: задание на доске и получатель совпадают, но сдача закрыта.
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (1000, ?, ?, ?, 'active', 1)",
        )
        .bind(s1)
        .bind(now)
        .bind(at(10, 11).end)
        .execute(&db.pool)
        .await
        .unwrap();
        db.scoped(1)
            .add_homework(1000, MaterialKind::Board, None, Some("Доска"), now)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at, owner_id)
             VALUES (1000, ?, ?, NULL)",
        )
        .bind(s1)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();
        db.scoped(1).cancel_lesson(1000).await.unwrap();

        // Урок без задания на доске: получатель есть, назначения на доске нет.
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (2000, ?, ?, ?, 'active', 1)",
        )
        .bind(s1)
        .bind(now)
        .bind(at(10, 11).end)
        .execute(&db.pool)
        .await
        .unwrap();
        db.scoped(1)
            .add_homework(2000, MaterialKind::Text, None, Some("Читать"), now)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at, owner_id)
             VALUES (2000, ?, ?, NULL)",
        )
        .bind(s1)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();

        // Ученик кабинета, но не получатель этого урока: доска и урок свои.
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (3000, ?, ?, ?, 'active', 1)",
        )
        .bind(s1)
        .bind(now)
        .bind(at(10, 11).end)
        .execute(&db.pool)
        .await
        .unwrap();
        db.scoped(1)
            .add_homework(3000, MaterialKind::Board, None, Some("Доска"), now)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at, owner_id)
             VALUES (3000, ?, ?, NULL)",
        )
        .bind(s3)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();

        // Чужой урок: отказ по владельцу, а не конфликт строки сдачи.
        sqlx::query(
            "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
             VALUES (4000, ?, ?, ?, 'active', 2)",
        )
        .bind(s2)
        .bind(now)
        .bind(at(10, 11).end)
        .execute(&db.pool)
        .await
        .unwrap();
        db.scoped(2)
            .add_homework(4000, MaterialKind::Board, None, Some("Доска"), now)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO homework_submissions (lesson_id, student_id, submitted_at, owner_id)
             VALUES (4000, ?, ?, NULL)",
        )
        .bind(s2)
        .bind(now)
        .execute(&db.pool)
        .await
        .unwrap();

        assert!(
            !db.scoped(1)
                .mark_submitted_once(1000, s1, now)
                .await
                .unwrap()
        );
        assert!(
            !db.scoped(1)
                .mark_submitted_once(2000, s1, now)
                .await
                .unwrap()
        );
        assert!(
            !db.scoped(1)
                .mark_submitted_once(3000, s3, now)
                .await
                .unwrap()
        );
        let err = db
            .scoped(1)
            .mark_submitted_once(4000, s2, now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("урок вне кабинета"), "{err}");

        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM homework_submissions")
            .fetch_one(&db.pool)
            .await
            .unwrap();
        assert_eq!(rows, 4);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Напоминания и просрочка ДЗ читаются и отмечаются только этим кабинетом;
    /// чужой урок не получает отметку и не попадает в выборку.
    #[tokio::test]
    async fn homework_reminders_are_scoped_to_owner() {
        let (db, path) = test_db("hw-reminders-scope").await;
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        seed_student_row(&db, 10, Some(1), true).await;
        seed_student_row(&db, 11, Some(2), true).await;
        let s1 = db.scoped(1).student_by_user_id(10).await.unwrap().unwrap().id;
        let s2 = db.scoped(2).student_by_user_id(11).await.unwrap().unwrap().id;
        let now = at(10, 11).start;
        let past = now - TimeDelta::hours(1);
        let (l1, l2) = (100_i64, 200_i64);
        for (lesson, student, owner, start) in
            [(l1, s1, 1_i64, at(8, 9)), (l2, s2, 2_i64, at(12, 13))]
        {
            sqlx::query(
                "INSERT INTO lessons (id, student_id, starts_at, ends_at, status, owner_id)
                 VALUES (?, ?, ?, ?, 'active', ?)",
            )
            .bind(lesson)
            .bind(student)
            .bind(start.start)
            .bind(start.end)
            .bind(owner)
            .execute(&db.pool)
            .await
            .unwrap();
            db.scoped(owner)
                .add_homework(lesson, MaterialKind::Board, None, Some("Доска"), now)
                .await
                .unwrap();
            db.scoped(owner)
                .set_homework_due(lesson, Some(past))
                .await
                .unwrap();
        }

        assert_eq!(
            db.scoped(1)
                .homework_reminders_due(now, 24)
                .await
                .unwrap()
                .iter()
                .map(|r| r.lesson_id)
                .collect::<Vec<_>>(),
            [l1]
        );
        assert_eq!(
            db.scoped(2)
                .homework_reminders_due(now, 24)
                .await
                .unwrap()
                .iter()
                .map(|r| r.lesson_id)
                .collect::<Vec<_>>(),
            [l2]
        );

        let err = db
            .scoped(1)
            .mark_homework_reminded(l2, s2, 3)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        let foreign_reminders: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM homework_reminders_sent WHERE lesson_id = ?")
                .bind(l2)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(foreign_reminders, 0);
        let err = db
            .scoped(1)
            .mark_homework_overdue(l2, now)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("вне кабинета"), "{err}");
        let foreign_overdue: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM homework_overdue_sent WHERE lesson_id = ?")
                .bind(l2)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(foreign_overdue, 0);

        // Просрочка видит только свой урок.
        assert_eq!(
            db.scoped(1)
                .homework_overdue_due(now)
                .await
                .unwrap()
                .iter()
                .map(|r| r.lesson_id)
                .collect::<Vec<_>>(),
            [l1]
        );

        // Свои отметки пишут владельца.
        db.scoped(1)
            .mark_homework_reminded(l1, s1, 3)
            .await
            .unwrap();
        let owner: Option<i64> = sqlx::query_scalar(
            "SELECT owner_id FROM homework_reminders_sent WHERE lesson_id = ? AND student_id = ?",
        )
        .bind(l1)
        .bind(s1)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(owner, Some(1));
        assert!(db.scoped(1).mark_homework_overdue(l1, now).await.unwrap());
        let owner: Option<i64> =
            sqlx::query_scalar("SELECT owner_id FROM homework_overdue_sent WHERE lesson_id = ?")
                .bind(l1)
                .fetch_one(&db.pool)
                .await
                .unwrap();
        assert_eq!(owner, Some(1));
        assert_no_fk_violations(&db).await;

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn clear_homework_resets_due_and_marks() {
        use chrono::TimeZone;

        let (db, path) = test_db("hw-clear").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();

        db.add_homework(lesson_id, MaterialKind::Text, None, Some("ДЗ 1"), now)
            .await
            .unwrap();
        db.add_homework(lesson_id, MaterialKind::Text, None, Some("ДЗ 2"), now)
            .await
            .unwrap();
        db.add_work(lesson_id, ivan.id, MaterialKind::Text, None, Some("Решение"), now)
            .await
            .unwrap();
        db.set_homework_due(lesson_id, Some(now + TimeDelta::hours(2))).await.unwrap();
        db.mark_homework_reminded(lesson_id, ivan.id, 24).await.unwrap();
        db.mark_homework_overdue(lesson_id, now).await.unwrap();

        assert_eq!(db.clear_homework(lesson_id).await.unwrap(), 2);
        assert_eq!(db.homework_count(lesson_id).await.unwrap(), 0);
        assert_eq!(db.lesson(lesson_id).await.unwrap().unwrap().homework_due, None);
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM homework_reminders_sent WHERE lesson_id = ?",
        )
        .bind(lesson_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 0);
        let marks: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM homework_overdue_sent WHERE lesson_id = ?",
        )
        .bind(lesson_id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
        assert_eq!(marks, 0);
        // Работы ученика не трогаем.
        assert_eq!(db.work_count(lesson_id).await.unwrap(), 1);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn work_comment_in_works() {
        use chrono::TimeZone;

        let (db, path) = parent_db("work-comment").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;

        db.add_work(
            lesson_id,
            ivan.id,
            MaterialKind::Text,
            None,
            Some("Решение"),
            now,
        )
        .await
        .unwrap();
        db.add_work(lesson_id, ivan.id, MaterialKind::Text, None, Some("Ещё"), now)
            .await
            .unwrap();

        let works = db.works(lesson_id).await.unwrap();
        assert_eq!(works.len(), 2);
        assert!(works.iter().all(|w| w.comment.is_none()));

        // Комментарий raw SQL: метод set_work_comment появится в следующей задаче.
        sqlx::query("UPDATE homework_works SET comment = 'Молодец' WHERE id = ?")
            .bind(works[0].id)
            .execute(&db.pool)
            .await
            .unwrap();
        let works = db.works(lesson_id).await.unwrap();
        assert_eq!(works[0].comment.as_deref(), Some("Молодец"));
        assert_eq!(works[0].student_name, "Иван");
        assert_eq!(works[1].comment, None);

        // student_works по-прежнему отдаёт Material без комментария.
        assert_eq!(db.student_works(lesson_id, ivan.id).await.unwrap().len(), 2);

        // Снятие комментария.
        sqlx::query("UPDATE homework_works SET comment = NULL WHERE id = ?")
            .bind(works[0].id)
            .execute(&db.pool)
            .await
            .unwrap();
        assert_eq!(db.works(lesson_id).await.unwrap()[0].comment, None);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn assignment_comment_in_infos() {
        use chrono::{SubsecRound, TimeDelta};

        let (db, path) = test_db("comment").await;
        let now = Utc::now().trunc_subsecs(0);
        let ivan = pupil(&db, 1, "Иван").await;
        let start = now + TimeDelta::days(1);
        let Booking::Added(lessons) = db
            .add_lessons(
                Who::Student(ivan.id),
                &[Interval::new(start, start + TimeDelta::hours(1))],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;
        let test = db.create_test("Тест", "{}", "{}", false, false, now).await.unwrap();
        let assignments = db
            .assign_test(test.id, &[ivan.id], Some(lesson_id), "{}", "{}", now)
            .await
            .unwrap();
        let a = assignments[0].id;

        // Без сдачи комментария нет во всех четырёх выдачах.
        assert_eq!(db.assignments_for_test(test.id).await.unwrap()[0].comment, None);
        assert_eq!(
            db.assignments_for_student(ivan.id).await.unwrap()[0].comment,
            None
        );
        assert_eq!(
            db.assignments_for_lesson(lesson_id, None).await.unwrap()[0].comment,
            None
        );
        assert_eq!(
            db.assignments_for_lesson(lesson_id, Some(ivan.id)).await.unwrap()[0].comment,
            None
        );

        // Сдано, но не проверено: комментария всё ещё нет.
        let first = db.add_submission(a, "{}", None, None, now).await.unwrap();
        assert_eq!(
            db.assignments_for_student(ivan.id).await.unwrap()[0].comment,
            None
        );

        // Проверка: комментарий последней сдачи виден во всех выдачах.
        db.review_submission(first.id, "5", Some("Молодец"), now)
            .await
            .unwrap();
        assert_eq!(
            db.assignments_for_test(test.id).await.unwrap()[0]
                .comment
                .as_deref(),
            Some("Молодец")
        );
        assert_eq!(
            db.assignments_for_student(ivan.id).await.unwrap()[0]
                .comment
                .as_deref(),
            Some("Молодец")
        );
        assert_eq!(
            db.assignments_for_lesson(lesson_id, None).await.unwrap()[0]
                .comment
                .as_deref(),
            Some("Молодец")
        );
        assert_eq!(
            db.assignments_for_lesson(lesson_id, Some(ivan.id)).await.unwrap()[0]
                .comment
                .as_deref(),
            Some("Молодец")
        );

        // Пересдача: последняя сдача новая, без комментария, пока не проверена.
        let second = db.add_submission(a, "{}", None, None, now).await.unwrap();
        assert_eq!(
            db.assignments_for_student(ivan.id).await.unwrap()[0].comment,
            None
        );
        db.review_submission(second.id, "4", Some("Хорошо"), now)
            .await
            .unwrap();
        assert_eq!(
            db.assignments_for_student(ivan.id).await.unwrap()[0]
                .comment
                .as_deref(),
            Some("Хорошо")
        );

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn attendance_set_change_clear_and_guard() {
        let (db, path) = parent_db("attendance-set").await;
        let ivan = pupil(&db, 1, "Иван").await;
        let Booking::Added(lessons) = db
            .add_lessons(Who::Student(ivan.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let active_id = lessons[0].id;
        let cancelled_id = lessons[1].id;
        assert!(db.cancel_lesson(cancelled_id).await.unwrap());

        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        let Booking::Added(group) = db
            .add_lessons(Who::Group(g.id), &[at(14, 15)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let group_id = group[0].id;

        // До отметки её нет.
        assert_eq!(db.lesson(active_id).await.unwrap().unwrap().attendance, None);

        // Постановка, смена и снятие отметки на активном уроке.
        assert!(
            db.set_attendance(active_id, Some(Attendance::Attended))
                .await
                .unwrap()
        );
        assert_eq!(
            db.lesson(active_id).await.unwrap().unwrap().attendance,
            Some(Attendance::Attended)
        );
        assert!(
            db.set_attendance(active_id, Some(Attendance::Absent))
                .await
                .unwrap()
        );
        assert_eq!(
            db.lesson(active_id).await.unwrap().unwrap().attendance,
            Some(Attendance::Absent)
        );
        assert!(db.set_attendance(active_id, None).await.unwrap());
        assert_eq!(db.lesson(active_id).await.unwrap().unwrap().attendance, None);

        // Отменённый урок не отмечается, несуществующий тоже.
        assert!(
            !db.set_attendance(cancelled_id, Some(Attendance::Attended))
                .await
                .unwrap()
        );
        assert_eq!(
            db.lesson(cancelled_id).await.unwrap().unwrap().attendance,
            None
        );
        assert!(
            !db.set_attendance(999, Some(Attendance::Attended))
                .await
                .unwrap()
        );

        // Групповой урок отмечается так же, как урок ученика.
        assert!(
            db.set_attendance(group_id, Some(Attendance::Absent))
                .await
                .unwrap()
        );
        assert_eq!(
            db.lesson(group_id).await.unwrap().unwrap().attendance,
            Some(Attendance::Absent)
        );
        let mine = db
            .student_lessons_from(ivan.id, at(0, 1).start)
            .await
            .unwrap();
        assert_eq!(mine.len(), 2);
        let marks: Vec<_> = mine.iter().map(|l| l.attendance).collect();
        assert_eq!(marks, [None, Some(Attendance::Absent)]);

        // CHECK: неизвестная отметка не сохраняется.
        let bad = sqlx::query("UPDATE lessons SET attendance = 'late' WHERE id = ?")
            .bind(active_id)
            .execute(&db.pool)
            .await;
        assert!(bad.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn student_comments_feed_newest_first() {
        use chrono::TimeZone;

        let (db, path) = parent_db("comments").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap();
        let ivan = pupil(&db, 1, "Иван").await;
        let maria = pupil(&db, 2, "Мария").await;

        let first = db.add_student_comment(ivan.id, "Первая", now).await.unwrap();
        assert_eq!(first.student_id, ivan.id);
        assert_eq!(first.text, "Первая");
        assert_eq!(first.created_at, now);
        assert!(first.id > 0);
        let second = db
            .add_student_comment(ivan.id, "Вторая", now + TimeDelta::hours(1))
            .await
            .unwrap();
        db.add_student_comment(maria.id, "Чужая", now).await.unwrap();

        // Лента: новые сверху, только заметки своего ученика.
        let feed = db.student_comments(ivan.id).await.unwrap();
        assert_eq!(feed.len(), 2);
        let texts: Vec<_> = feed.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Вторая", "Первая"]);
        let ids: Vec<_> = feed.iter().map(|c| c.id).collect();
        assert_eq!(ids, [second.id, first.id]);
        let times: Vec<_> = feed.iter().map(|c| c.created_at).collect();
        assert_eq!(times, [now + TimeDelta::hours(1), now]);
        let feed = db.student_comments(maria.id).await.unwrap();
        let texts: Vec<_> = feed.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Чужая"]);
        assert!(db.student_comments(999).await.unwrap().is_empty());

        // Удаление: повторное и несуществующее дают false, чужая лента не задета.
        assert!(db.delete_student_comment(first.id).await.unwrap());
        assert!(!db.delete_student_comment(first.id).await.unwrap());
        let feed = db.student_comments(ivan.id).await.unwrap();
        let texts: Vec<_> = feed.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Вторая"]);
        let feed = db.student_comments(maria.id).await.unwrap();
        let texts: Vec<_> = feed.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, ["Чужая"]);
        assert!(!db.delete_student_comment(999).await.unwrap());

        // Текст хранится как передан: trim — на сервисе.
        let spaced = db
            .add_student_comment(ivan.id, "  с пробелами  ", now)
            .await
            .unwrap();
        assert_eq!(spaced.text, "  с пробелами  ");

        // Внешний ключ: заметки о несуществующем ученике нет.
        assert!(db.add_student_comment(999, "x", now).await.is_err());

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn work_comment_and_student_details() {
        use chrono::TimeZone;

        let (db, path) = parent_db("work-details").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let ivan = pupil(&db, 1, "Иван").await;
        let petr = pupil(&db, 2, "Пётр").await;

        let g = db.upsert_group("Python").await.unwrap();
        db.toggle_member(g.id, ivan.id).await.unwrap();
        db.toggle_member(g.id, petr.id).await.unwrap();
        let Booking::Added(lessons) = db
            .add_lessons(Who::Group(g.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let lesson_id = lessons[0].id;

        db.add_work(
            lesson_id,
            ivan.id,
            MaterialKind::Text,
            None,
            Some("Решение Ивана"),
            now,
        )
        .await
        .unwrap();
        db.add_work(lesson_id, ivan.id, MaterialKind::Document, Some("WORK"), None, now)
            .await
            .unwrap();
        db.add_work(
            lesson_id,
            petr.id,
            MaterialKind::Text,
            None,
            Some("Решение Петра"),
            now,
        )
        .await
        .unwrap();

        // Id работ берём из works(): порядок по имени ученика, затем по id.
        let all = db.works(lesson_id).await.unwrap();
        assert_eq!(all.len(), 3);

        // Чья работа: без JOIN, работает и для несуществующей.
        assert_eq!(db.work_student(all[0].id).await.unwrap(), Some(ivan.id));
        assert_eq!(db.work_student(all[2].id).await.unwrap(), Some(petr.id));
        assert_eq!(db.work_student(999).await.unwrap(), None);

        // Только свои работы, с именем, без комментария, в порядке добавления.
        let mine = db.student_work_details(lesson_id, ivan.id).await.unwrap();
        assert_eq!(mine.len(), 2);
        let ids: Vec<_> = mine.iter().map(|w| w.id).collect();
        assert_eq!(ids, [all[0].id, all[1].id]);
        assert!(mine.iter().all(|w| w.student_name == "Иван"));
        assert!(mine.iter().all(|w| w.comment.is_none()));
        assert_eq!(mine[0].text.as_deref(), Some("Решение Ивана"));
        assert_eq!(mine[1].file_id.as_deref(), Some("WORK"));
        let others = db.student_work_details(lesson_id, petr.id).await.unwrap();
        assert_eq!(others.len(), 1);
        assert_eq!(others[0].student_name, "Пётр");
        assert_eq!(others[0].comment, None);

        // Постановка комментария: только у указанной работы.
        assert!(db.set_work_comment(all[0].id, Some("Молодец")).await.unwrap());
        let mine = db.student_work_details(lesson_id, ivan.id).await.unwrap();
        assert_eq!(mine[0].comment.as_deref(), Some("Молодец"));
        assert_eq!(mine[1].comment, None);
        let others = db.student_work_details(lesson_id, petr.id).await.unwrap();
        assert_eq!(others[0].comment, None);

        // Смена и снятие.
        assert!(db.set_work_comment(all[0].id, Some("Хорошо")).await.unwrap());
        let mine = db.student_work_details(lesson_id, ivan.id).await.unwrap();
        assert_eq!(mine[0].comment.as_deref(), Some("Хорошо"));
        assert!(db.set_work_comment(all[0].id, None).await.unwrap());
        let mine = db.student_work_details(lesson_id, ivan.id).await.unwrap();
        assert_eq!(mine[0].comment, None);

        // Несуществующая работа не комментируется.
        assert!(!db.set_work_comment(999, Some("x")).await.unwrap());

        // Пустая строка хранится как есть: «пустое → null» — на сервисе.
        assert!(db.set_work_comment(all[0].id, Some("")).await.unwrap());
        let mine = db.student_work_details(lesson_id, ivan.id).await.unwrap();
        assert_eq!(mine[0].comment.as_deref(), Some(""));

        // Пустые выдачи: чужой ученик и несуществующий урок.
        assert!(db.student_work_details(lesson_id, 999).await.unwrap().is_empty());
        assert!(db.student_work_details(999, ivan.id).await.unwrap().is_empty());

        // student_works не изменилась: по-прежнему Material в порядке id.
        let materials = db.student_works(lesson_id, ivan.id).await.unwrap();
        assert_eq!(materials.len(), 2);
        assert_eq!(materials[0].id, all[0].id);
        assert_eq!(materials[1].id, all[1].id);

        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn payments_are_per_tutor() {
        use chrono::SubsecRound;
        let (db, path) = test_db("payments-owners").await;
        let now = Utc::now().trunc_subsecs(0);
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        let own_student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign_student = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        let Booking::Added(own_lessons) = db
            .scoped(1)
            .add_lessons(Who::Student(own_student.id), &[at(10, 11)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let own_lesson = own_lessons[0].id;
        let Booking::Added(foreign_lessons) = db
            .scoped(2)
            .add_lessons(Who::Student(foreign_student.id), &[at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let foreign_lesson = foreign_lessons[0].id;

        let own = db
            .scoped(1)
            .add_payment(own_student.id, None, None, 4, 6000, due, now)
            .await
            .unwrap();
        let foreign = db
            .scoped(2)
            .add_payment(foreign_student.id, None, None, 2, 3000, due, now)
            .await
            .unwrap();
        let per = db
            .scoped(1)
            .add_payment(own_student.id, None, Some(own_lesson), 1, 1500, due, now)
            .await
            .unwrap();
        db.scoped(1)
            .update_payment(
                own.id,
                &PaymentPatch { paid: Some(true), ..Default::default() },
                now,
            )
            .await
            .unwrap();

        // Чужие счета, их ученики и остатки не видны.
        assert!(db.scoped(2).payment_by_id(own.id).await.unwrap().is_none());
        assert!(
            db.scoped(2)
                .payments_for_student(own_student.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.scoped(2)
                .current_payment(own_student.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(db.scoped(2).payment_balance(own.id).await.unwrap(), None);
        assert!(
            db.scoped(2)
                .fifo_payment(own_student.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.scoped(1)
                .payment_for_lesson(own_student.id, own_lesson)
                .await
                .unwrap()
                .map(|p| p.id),
            Some(per.id)
        );
        assert!(
            db.scoped(2)
                .payment_for_lesson(own_student.id, own_lesson)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.scoped(1)
                .fifo_payment(own_student.id)
                .await
                .unwrap()
                .map(|p| p.id),
            Some(own.id)
        );

        // Чужая правка и удаление ничего не меняют.
        assert!(
            db.scoped(2)
                .update_payment(
                    own.id,
                    &PaymentPatch { amount: Some(1), ..Default::default() },
                    now,
                )
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.scoped(2)
                .update_payment_with_consumption(
                    own.id,
                    &PaymentPatch { paid: Some(false), ..Default::default() },
                    now,
                )
                .await
                .unwrap()
                .is_none()
        );
        assert!(!db.scoped(2).delete_payment(own.id).await.unwrap());
        assert_eq!(
            db.scoped(1).payment_by_id(own.id).await.unwrap().unwrap().amount,
            6000
        );

        // Чужой ученик или урок отвергаются до вставки.
        let err = db
            .scoped(1)
            .add_payment(foreign_student.id, None, None, 1, 100, due, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ученик вне кабинета"), "{err}");
        let err = db
            .scoped(1)
            .add_payment(own_student.id, None, Some(foreign_lesson), 1, 100, due, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("урок вне кабинета"), "{err}");

        // Статистика считает только свои счета.
        let from = now - TimeDelta::days(1);
        let to = now + TimeDelta::days(1);
        assert_eq!(
            db.scoped(1).payment_stats(from, to).await.unwrap(),
            PaymentStats { paid_count: 1, paid_amount: 6000, unpaid_count: 1, unpaid_amount: 1500 }
        );
        assert_eq!(
            db.scoped(2).payment_stats(from, to).await.unwrap(),
            PaymentStats { paid_count: 0, paid_amount: 0, unpaid_count: 1, unpaid_amount: 3000 }
        );

        // Чек к чужому счёту отвергается; свой виден только своему кабинету.
        let err = db
            .scoped(2)
            .add_receipt(
                own.id,
                "r0",
                "c.png",
                "image/png",
                1,
                ReceiptRole::Student,
                foreign_student.user_id,
                now,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("счёт вне кабинета"), "{err}");
        let receipt = db
            .scoped(1)
            .add_receipt(
                own.id,
                "r1",
                "c.png",
                "image/png",
                1,
                ReceiptRole::Student,
                own_student.user_id,
                now,
            )
            .await
            .unwrap();
        assert!(
            db.scoped(2)
                .receipts_for_payment(own.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(db.scoped(2).receipt_by_id(receipt.id).await.unwrap().is_none());
        assert_eq!(db.scoped(2).receipt_count(own.id).await.unwrap(), 0);

        // Ручное списание с чужого счёта отвергается; своё видно.
        let err = db
            .scoped(2)
            .add_manual_consumption(own.id, own_student.id, -1, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("счёт вне кабинета"), "{err}");
        db.scoped(1)
            .add_manual_consumption(own.id, own_student.id, -1, now)
            .await
            .unwrap();

        // Удаление счёта убирает чек и журнал; чужой счёт остаётся.
        assert!(db.scoped(1).delete_payment(own.id).await.unwrap());
        assert!(db.scoped(1).payment_by_id(own.id).await.unwrap().is_none());
        assert!(
            db.scoped(1)
                .payment_by_id(foreign.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM payment_receipts WHERE payment_id = {}",
                own.id
            ))
            .await
            .unwrap(),
            0
        );
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM payment_consumptions WHERE payment_id = {}",
                own.id
            ))
            .await
            .unwrap(),
            0
        );
        assert!(db.scoped(2).payment_by_id(foreign.id).await.unwrap().is_some());

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn receipts_and_consumptions_are_per_tutor() {
        use chrono::TimeZone;
        let (db, path) = test_db("consumptions-owners").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 12, 0, 0).unwrap();
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        let own_student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign_student = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        let Booking::Added(own_lessons) = db
            .scoped(1)
            .add_lessons(
                Who::Student(own_student.id),
                &[at(10, 11), at(12, 13), at(14, 15), at(8, 9)],
            )
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2, l3, l4) =
            (own_lessons[0].id, own_lessons[1].id, own_lessons[2].id, own_lessons[3].id);
        let Booking::Added(foreign_lessons) = db
            .scoped(2)
            .add_lessons(Who::Student(foreign_student.id), &[at(16, 17)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let foreign_lesson = foreign_lessons[0].id;
        let own = db
            .scoped(1)
            .add_payment(own_student.id, None, None, 8, 12000, due, now)
            .await
            .unwrap();
        let foreign_payment = db
            .scoped(2)
            .add_payment(foreign_student.id, None, Some(foreign_lesson), 1, 1500, due, now)
            .await
            .unwrap();

        // Своя строка создаётся один раз; чужому кабинету не видна.
        assert!(
            db.scoped(1)
                .insert_consumption(own.id, Some(l1), own_student.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        assert!(
            !db.scoped(1)
                .insert_consumption(own.id, Some(l1), own_student.id, -1, ConsumptionReason::Attended, now)
                .await
                .unwrap()
        );
        let row = db
            .scoped(1)
            .consumption_for_lesson(l1, own_student.id)
            .await
            .unwrap()
            .unwrap();
        assert!(db.scoped(2).consumption_by_id(row.id).await.unwrap().is_none());
        assert!(
            db.scoped(2)
                .consumption_for_lesson(l1, own_student.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            db.scoped(2)
                .consumptions_for_student(own_student.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            db.scoped(2)
                .pending_consumptions(own_student.id)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.scoped(1).consumption_by_id(row.id).await.unwrap().map(|c| c.id),
            Some(row.id)
        );
        assert_eq!(
            db.scoped(1)
                .consumptions_for_student(own_student.id)
                .await
                .unwrap()
                .len(),
            1
        );

        // Чужой счёт отвергается сторожем до UNIQUE-пары.
        let err = db
            .scoped(2)
            .insert_consumption(own.id, Some(l1), own_student.id, 0, ConsumptionReason::Pending, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("счёт вне кабинета"), "{err}");

        // Захваченная чужим кабинетом пара — ошибка, а не «уже записано».
        db.exec_test_sql(&format!(
            "DELETE FROM payment_consumptions WHERE lesson_id = {l1} AND student_id = {sid};
             INSERT INTO payment_consumptions
                 (owner_id, payment_id, lesson_id, student_id, delta, reason, created_at)
             VALUES (2, {}, {l1}, {sid}, -1, 'attended', '2026-11-03T10:00:00Z')",
            own.id,
            sid = own_student.id
        ))
        .await
        .unwrap();
        let err = db
            .scoped(1)
            .insert_consumption(own.id, Some(l1), own_student.id, -1, ConsumptionReason::Attended, now)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains(&format!(
                "списание принадлежит другому кабинету: урок {l1}, ученик {}",
                own_student.id
            )),
            "{err}"
        );

        // Pending-поток: чужой кабинет не решает и не списывает.
        assert!(
            db.scoped(1)
                .insert_consumption(own.id, Some(l2), own_student.id, 0, ConsumptionReason::Pending, now)
                .await
                .unwrap()
        );
        let pending = db
            .scoped(1)
            .consumption_for_lesson(l2, own_student.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            db.scoped(1)
                .pending_consumptions(own_student.id)
                .await
                .unwrap()
                .len(),
            1
        );
        assert!(db.scoped(2).forgive_pending(pending.id).await.unwrap().is_none());
        // Целевой счёт чужого кабинета отвергается сторожем до UPDATE.
        let err = db.scoped(2).burn_pending(pending.id, own.id).await.unwrap_err();
        assert!(err.to_string().contains("счёт вне кабинета"), "{err}");
        let forgiven = db.scoped(1).forgive_pending(pending.id).await.unwrap().unwrap();
        assert_eq!(forgiven.reason, ConsumptionReason::Forgiven);
        assert!(db.scoped(1).forgive_pending(pending.id).await.unwrap().is_none());
        assert!(
            db.scoped(1)
                .insert_consumption(own.id, Some(l3), own_student.id, 0, ConsumptionReason::Pending, now)
                .await
                .unwrap()
        );
        let fresh = db
            .scoped(1)
            .consumption_for_lesson(l3, own_student.id)
            .await
            .unwrap()
            .unwrap();
        let burned = db.scoped(1).burn_pending(fresh.id, own.id).await.unwrap().unwrap();
        assert_eq!(burned.reason, ConsumptionReason::AbsenceBurn);
        assert_eq!(burned.delta, -1);
        assert!(
            db.scoped(2)
                .burn_pending(fresh.id, foreign_payment.id)
                .await
                .unwrap()
                .is_none()
        );

        // Кандидаты: свой прошедший урок с отметкой виден только своему кабинету.
        assert!(db.scoped(1).set_attendance(l4, Some(Attendance::Attended)).await.unwrap());
        let scan = Utc.with_ymd_and_hms(2026, 11, 3, 18, 0, 0).unwrap();
        let rows = db.scoped(1).consumption_candidates(scan).await.unwrap();
        assert!(
            rows.iter()
                .any(|r| r.lesson_id == l4 && r.student_id == own_student.id),
            "{rows:?}"
        );
        assert!(db.scoped(2).consumption_candidates(scan).await.unwrap().is_empty());

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Запись, берущая чужой id, не должна привязаться к родителю из другого
    /// кабинета: сдача, файл, чек, отметка напоминания и журнал проверяют
    /// владельца под тем же write-lock, что и пишут.
    #[tokio::test]
    async fn writes_require_owning_parents_in_same_scope() {
        use chrono::SubsecRound;
        let (db, path) = test_db("write-parents").await;
        let now = Utc::now().trunc_subsecs(0);
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        let own_student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let own = db
            .scoped(1)
            .create_test("Свой", "{\"v\":1}", "{}", true, false, now)
            .await
            .unwrap();
        let Booking::Added(own_lessons) = db
            .scoped(1)
            .add_lessons(Who::Student(own_student.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2) = (own_lessons[0].id, own_lessons[1].id);

        let a = db
            .scoped(1)
            .assign_test(own.id, &[own_student.id], Some(l1), "{}", "{}", now)
            .await
            .unwrap()
            .remove(0);
        let payment = db
            .scoped(1)
            .add_payment(own_student.id, None, None, 4, 6000, due, now)
            .await
            .unwrap();
        assert!(
            db.scoped(1)
                .insert_consumption(
                    payment.id,
                    Some(l2),
                    own_student.id,
                    0,
                    ConsumptionReason::Pending,
                    now,
                )
                .await
                .unwrap()
        );
        let pending = db
            .scoped(1)
            .consumption_for_lesson(l2, own_student.id)
            .await
            .unwrap()
            .unwrap();

        // Назначение, переписанное другому кабинету при валидном FK.
        db.exec_test_sql(&format!(
            "UPDATE test_assignments SET owner_id = 2 WHERE id = {}",
            a.id
        ))
        .await
        .unwrap();
        for err in [
            db.scoped(1)
                .add_submission(a.id, "{}", None, None, now)
                .await
                .unwrap_err(),
            db.scoped(1)
                .add_upload(a.id, "q", "f.png", "image/png", 1, "rnd", now)
                .await
                .unwrap_err(),
        ] {
            assert!(
                err.to_string().contains("назначение вне кабинета"),
                "{err}"
            );
        }
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_submissions")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM test_uploads")
                .await
                .unwrap(),
            0
        );
        db.exec_test_sql(&format!(
            "UPDATE test_assignments SET owner_id = 1 WHERE id = {}",
            a.id
        ))
        .await
        .unwrap();

        // Счёт, переписанный другому кабинету: ни чек, ни отметка, ни журнал
        // не должны к нему привязаться.
        db.exec_test_sql(&format!(
            "UPDATE payments SET owner_id = 2 WHERE id = {}",
            payment.id
        ))
        .await
        .unwrap();
        for err in [
            db.scoped(1)
                .add_receipt(
                    payment.id,
                    "r",
                    "c.png",
                    "image/png",
                    1,
                    ReceiptRole::Student,
                    own_student.user_id,
                    now,
                )
                .await
                .unwrap_err(),
            db.scoped(1)
                .mark_payment_reminded(payment.id, 3)
                .await
                .unwrap_err(),
            db.scoped(1)
                .add_manual_consumption(payment.id, own_student.id, -1, now)
                .await
                .unwrap_err(),
            db.scoped(1)
                .insert_consumption(
                    payment.id,
                    Some(l1),
                    own_student.id,
                    -1,
                    ConsumptionReason::Attended,
                    now,
                )
                .await
                .unwrap_err(),
            db.scoped(1)
                .burn_pending(pending.id, payment.id)
                .await
                .unwrap_err(),
        ] {
            assert!(err.to_string().contains("счёт вне кабинета"), "{err}");
        }
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM payment_receipts")
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            db.scalar_test_sql("SELECT COUNT(*) FROM payment_reminders_sent")
                .await
                .unwrap(),
            0
        );
        db.exec_test_sql(&format!(
            "UPDATE payments SET owner_id = 1 WHERE id = {}",
            payment.id
        ))
        .await
        .unwrap();
        let still_pending = db
            .scoped(1)
            .consumption_by_id(pending.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(still_pending.reason, ConsumptionReason::Pending);
        assert_eq!(still_pending.payment_id, payment.id);

        // Ученик и урок проверяются так же.
        db.exec_test_sql(&format!(
            "UPDATE students SET owner_id = 2 WHERE id = {}",
            own_student.id
        ))
        .await
        .unwrap();
        for err in [
            db.scoped(1)
                .add_manual_consumption(payment.id, own_student.id, -1, now)
                .await
                .unwrap_err(),
            db.scoped(1)
                .insert_consumption(
                    payment.id,
                    Some(l1),
                    own_student.id,
                    -1,
                    ConsumptionReason::Attended,
                    now,
                )
                .await
                .unwrap_err(),
        ] {
            assert!(err.to_string().contains("ученик вне кабинета"), "{err}");
        }
        db.exec_test_sql(&format!(
            "UPDATE students SET owner_id = 1 WHERE id = {}",
            own_student.id
        ))
        .await
        .unwrap();
        db.exec_test_sql(&format!(
            "UPDATE lessons SET owner_id = 2 WHERE id = {l1}"
        ))
        .await
        .unwrap();
        let err = db
            .scoped(1)
            .insert_consumption(
                payment.id,
                Some(l1),
                own_student.id,
                -1,
                ConsumptionReason::Attended,
                now,
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("урок вне кабинета"), "{err}");
        db.exec_test_sql(&format!(
            "UPDATE lessons SET owner_id = 1 WHERE id = {l1}"
        ))
        .await
        .unwrap();

        // После восстановления владельцев своя запись снова проходит.
        assert!(
            db.scoped(1)
                .add_upload(a.id, "q", "f.png", "image/png", 1, "rnd", now)
                .await
                .is_ok()
        );

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Существующая отметка напоминания с чужим владельцем (переиспользованный
    /// id счёта) могла уже означать доставку: вызов не отправляет повторно,
    /// возвращает false и не меняет строку.
    #[tokio::test]
    async fn foreign_owner_payment_reminder_mark_skips_without_mutation() {
        use chrono::SubsecRound;
        let (db, path) = test_db("reminder-mark-foreign").await;
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        let student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let now = Utc::now().trunc_subsecs(0);
        let payment = db
            .scoped(1)
            .add_payment(student.id, None, None, 2, 3000, due, now)
            .await
            .unwrap();
        db.exec_test_sql(&format!(
            "INSERT INTO payment_reminders_sent (payment_id, days_before, owner_id)
             VALUES ({}, 3, 2)",
            payment.id
        ))
        .await
        .unwrap();

        let today = NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let before = db.scoped(1).unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].sent_days, None);

        // Доставка могла уже состояться: не отправляем и не переписываем строку.
        assert!(!db.scoped(1).mark_payment_reminded(payment.id, 3).await.unwrap());
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT owner_id FROM payment_reminders_sent
                 WHERE payment_id = {} AND days_before = 3",
                payment.id
            ))
            .await
            .unwrap(),
            2
        );
        assert!(!db.scoped(1).mark_payment_reminded(payment.id, 3).await.unwrap());
        let after = db.scoped(1).unpaid_payments_due(today, 3).await.unwrap();
        assert_eq!(after.len(), 1);
        // Чужая строка по-прежнему не видна в `sent_days`, но и новой не появилось.
        assert_eq!(after[0].sent_days, None);
        assert_eq!(
            db.scalar_test_sql(&format!(
                "SELECT COUNT(*) FROM payment_reminders_sent WHERE payment_id = {}",
                payment.id
            ))
            .await
            .unwrap(),
            1
        );

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    /// Чтения журнала и чеков по известному id требуют, чтобы все родители
    /// строки (счёт, ученик, урок) принадлежали тому же кабинету. Повреждённые
    /// строки с валидными внешними ключами не читаются.
    #[tokio::test]
    async fn ledger_and_receipt_reads_require_owning_parents() {
        use chrono::SubsecRound;
        let (db, path) = test_db("read-parents").await;
        let now = Utc::now().trunc_subsecs(0);
        let due = NaiveDate::from_ymd_opt(2026, 11, 15).unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        let student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let Booking::Added(lessons) =
            db.scoped(1).add_lessons(Who::Student(student.id), &[at(10, 11), at(12, 13)]).await.unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2) = (lessons[0].id, lessons[1].id);
        let payment = db
            .scoped(1)
            .add_payment(student.id, None, None, 4, 6000, due, now)
            .await
            .unwrap();
        let receipt = db
            .scoped(1)
            .add_receipt(
                payment.id,
                "r",
                "c.png",
                "image/png",
                1,
                ReceiptRole::Student,
                student.user_id,
                now,
            )
            .await
            .unwrap();
        assert!(
            db.scoped(1)
                .insert_consumption(
                    payment.id,
                    Some(l1),
                    student.id,
                    -1,
                    ConsumptionReason::Attended,
                    now,
                )
                .await
                .unwrap()
        );
        assert!(
            db.scoped(1)
                .insert_consumption(
                    payment.id,
                    Some(l2),
                    student.id,
                    0,
                    ConsumptionReason::Pending,
                    now,
                )
                .await
                .unwrap()
        );
        let attended = db
            .scoped(1)
            .consumption_for_lesson(l1, student.id)
            .await
            .unwrap()
            .unwrap();

        // Исходно всё читается.
        assert!(db.scoped(1).consumption_by_id(attended.id).await.unwrap().is_some());
        assert_eq!(db.scoped(1).consumptions_for_student(student.id).await.unwrap().len(), 2);
        assert_eq!(db.scoped(1).pending_consumptions(student.id).await.unwrap().len(), 1);
        assert!(db.scoped(1).receipt_by_id(receipt.id).await.unwrap().is_some());
        assert_eq!(db.scoped(1).receipt_count(payment.id).await.unwrap(), 1);

        // Чужой счёт у всех детей: ни журнал, ни чеки не читаются.
        db.exec_test_sql(&format!(
            "UPDATE payments SET owner_id = 2 WHERE id = {}",
            payment.id
        ))
        .await
        .unwrap();
        assert!(db.scoped(1).consumption_by_id(attended.id).await.unwrap().is_none());
        assert!(
            db.scoped(1)
                .consumption_for_lesson(l1, student.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(db.scoped(1).consumptions_for_student(student.id).await.unwrap().is_empty());
        assert!(db.scoped(1).pending_consumptions(student.id).await.unwrap().is_empty());
        assert!(db.scoped(1).receipt_by_id(receipt.id).await.unwrap().is_none());
        assert!(db.scoped(1).receipts_for_payment(payment.id).await.unwrap().is_empty());
        assert_eq!(db.scoped(1).receipt_count(payment.id).await.unwrap(), 0);
        db.exec_test_sql(&format!(
            "UPDATE payments SET owner_id = 1 WHERE id = {}",
            payment.id
        ))
        .await
        .unwrap();

        // Чужой урок скрывает только строки этого урока.
        db.exec_test_sql(&format!(
            "UPDATE lessons SET owner_id = 2 WHERE id = {l1}"
        ))
        .await
        .unwrap();
        assert!(db.scoped(1).consumption_by_id(attended.id).await.unwrap().is_none());
        assert!(
            db.scoped(1)
                .consumption_for_lesson(l1, student.id)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(db.scoped(1).consumptions_for_student(student.id).await.unwrap().len(), 1);
        assert_eq!(db.scoped(1).pending_consumptions(student.id).await.unwrap().len(), 1);
        db.exec_test_sql(&format!(
            "UPDATE lessons SET owner_id = 1 WHERE id = {l1}"
        ))
        .await
        .unwrap();

        // Чужой ученик скрывает весь его журнал; чек по-прежнему у своего счёта.
        db.exec_test_sql(&format!(
            "UPDATE students SET owner_id = 2 WHERE id = {}",
            student.id
        ))
        .await
        .unwrap();
        assert!(db.scoped(1).consumption_by_id(attended.id).await.unwrap().is_none());
        assert!(db.scoped(1).consumptions_for_student(student.id).await.unwrap().is_empty());
        assert!(db.scoped(1).pending_consumptions(student.id).await.unwrap().is_empty());
        assert!(db.scoped(1).receipt_by_id(receipt.id).await.unwrap().is_some());
        db.exec_test_sql(&format!(
            "UPDATE students SET owner_id = 1 WHERE id = {}",
            student.id
        ))
        .await
        .unwrap();

        // После восстановления строки снова видны.
        assert!(db.scoped(1).consumption_by_id(attended.id).await.unwrap().is_some());
        assert_eq!(db.scoped(1).consumptions_for_student(student.id).await.unwrap().len(), 2);
        assert_eq!(db.scoped(1).receipts_for_payment(payment.id).await.unwrap().len(), 1);

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }

    #[tokio::test]
    async fn lesson_warnings_are_per_tutor() {
        use chrono::TimeZone;
        let (db, path) = test_db("warnings-owners").await;
        let now = Utc.with_ymd_and_hms(2026, 11, 3, 9, 0, 0).unwrap();
        seed_tutor(&db, 1, "Первый", "active").await;
        seed_tutor(&db, 2, "Второй", "active").await;
        db.upsert_user(&user(10, None, "Иван")).await.unwrap();
        db.upsert_user(&user(11, None, "Пётр")).await.unwrap();
        let own_student = db.scoped(1).add_student(10, "Иван", None).await.unwrap();
        let foreign_student = db.scoped(2).add_student(11, "Пётр", None).await.unwrap();
        let Booking::Added(own_lessons) = db
            .scoped(1)
            .add_lessons(Who::Student(own_student.id), &[at(10, 11), at(12, 13)])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let (l1, l2) = (own_lessons[0].id, own_lessons[1].id);

        // Своё предупреждение создаётся один раз; повтор сохраняет время.
        assert!(
            db.scoped(1)
                .add_lesson_warning(l1, own_student.id, now)
                .await
                .unwrap()
        );
        assert!(
            !db.scoped(1)
                .add_lesson_warning(l1, own_student.id, now + TimeDelta::hours(1))
                .await
                .unwrap()
        );
        assert_eq!(
            db.scoped(1)
                .lesson_warning(l1, own_student.id)
                .await
                .unwrap()
                .map(|w| w.warned_at),
            Some(now)
        );

        // Чужое предупреждение не видно; чужой урок не принимает запись.
        assert!(
            db.scoped(2)
                .lesson_warning(l1, own_student.id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !db.scoped(2)
                .lesson_warning_exists(l1, own_student.id)
                .await
                .unwrap()
        );
        assert!(db.scoped(1).lesson_warning_exists(l1, own_student.id).await.unwrap());
        let err = db
            .scoped(2)
            .add_lesson_warning(l1, own_student.id, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("урок вне кабинета"), "{err}");
        let err = db
            .scoped(1)
            .add_lesson_warning(l1, foreign_student.id, now)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("ученик вне кабинета"), "{err}");

        // Пара, занятая строкой другого кабинета, — ошибка, а не «уже записано».
        db.exec_test_sql(&format!(
            "INSERT INTO lesson_warnings (lesson_id, student_id, warned_at, owner_id)
             VALUES ({l2}, {}, '2026-11-03T09:00:00Z', 2)",
            own_student.id
        ))
        .await
        .unwrap();
        assert!(
            !db.scoped(1)
                .lesson_warning_exists(l2, own_student.id)
                .await
                .unwrap()
        );
        let err = db
            .scoped(1)
            .add_lesson_warning(l2, own_student.id, now)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains(&format!(
                "предупреждение принадлежит другому кабинету: урок {l2}, ученик {}",
                own_student.id
            )),
            "{err}"
        );

        // Несуществующий урок отвергается сторожем до FK.
        assert!(db.scoped(1).add_lesson_warning(999, own_student.id, now).await.is_err());

        assert_no_fk_violations(&db).await;
        drop(db);
        let _ = std::fs::remove_file(&path);
    }
}
