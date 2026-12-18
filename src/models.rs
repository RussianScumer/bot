use chrono::{DateTime, NaiveDate, Utc};
use sqlx::FromRow;

#[derive(Debug, Clone, FromRow)]
pub struct User {
    pub id: i64,
    pub username: Option<String>,
    pub name: String,
}

#[derive(Debug, Clone, FromRow)]
pub struct Student {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub note: Option<String>,
    pub active: bool,
    /// Цена занятия в целых рублях; `None` — не задана.
    pub price: Option<i64>,
    /// Длительность занятия в целых минутах; `None` — глобальная длительность.
    pub lesson_minutes: Option<i64>,
    /// Режим оплаты разовых занятий.
    pub payment_mode_individual: PaymentMode,
    /// Режим оплаты групповых занятий.
    pub payment_mode_group: PaymentMode,
    /// Получатель напоминаний об оплате.
    pub payment_reminder_recipient: ReminderRecipient,
}

/// Родитель: зеркало ученика без заметки и цены.
#[derive(Debug, Clone, FromRow)]
pub struct Parent {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub active: bool,
}

/// Отменённый урок остаётся в базе, но не занимает время.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum LessonStatus {
    Active,
    Cancelled,
}

/// Отметка репетитора о посещении урока: был или пропустил.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize, serde::Deserialize)]
#[sqlx(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum Attendance {
    Attended,
    Absent,
}

/// Режим оплаты занятий ученика: пакетом или поурочно.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize, serde::Deserialize)]
#[sqlx(rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum PaymentMode {
    Package,
    PerLesson,
}

/// Получатель напоминаний об оплате: ученик, ученик с родителем или родитель.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize, serde::Deserialize)]
#[sqlx(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum ReminderRecipient {
    Student,
    Both,
    Parent,
}

#[derive(Debug, Clone, FromRow)]
pub struct Lesson {
    pub id: i64,
    /// Ученик разового или серийного урока; `None` у группового.
    pub student_id: Option<i64>,
    /// Группа группового урока; `None` у урока ученика.
    pub group_id: Option<i64>,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    /// Общий у всех уроков одной повторяющейся серии, `None` у разового.
    pub series_id: Option<i64>,
    pub status: LessonStatus,
    /// Напоминание об этом уроке уже отправлено.
    pub reminded: bool,
}

/// Группа учеников с общими уроками.
#[derive(Debug, Clone, FromRow)]
pub struct Group {
    pub id: i64,
    pub name: String,
    /// Длительность занятия в целых минутах; `None` — глобальная длительность.
    pub lesson_minutes: Option<i64>,
}

/// Чей урок: ученика или группы. Хранится в `lessons.student_id` или `lessons.group_id`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Student(i64),
    Group(i64),
}

/// Урок, о котором, возможно, пора напомнить.
#[derive(Debug, Clone, FromRow)]
pub struct UpcomingLesson {
    pub lesson_id: i64,
    pub starts_at: DateTime<Utc>,
    /// Имя ученика или `👥 <группа>` у группового урока.
    pub title: String,
    /// Самое близкое к уроку уже отправленное напоминание, в минутах до начала.
    pub sent_min: Option<i64>,
    /// Ссылка на трансляцию ученика или группы урока.
    pub stream_url: Option<String>,
    /// Ссылка на доску ученика или группы урока.
    pub board_url: Option<String>,
}

/// Урок с подписью: для недели репетитора, карточки урока и `/my`.
#[derive(Debug, Clone, FromRow)]
pub struct LessonDetails {
    pub id: i64,
    pub starts_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
    pub series_id: Option<i64>,
    pub status: LessonStatus,
    /// Ученик урока; `None` у группового.
    pub student_id: Option<i64>,
    /// Группа урока; `None` у урока ученика.
    pub group_id: Option<i64>,
    /// Имя ученика или `👥 <группа>` у группового урока.
    pub title: String,
    /// Ссылка на трансляцию ученика или группы урока.
    pub stream_url: Option<String>,
    /// Ссылка на доску ученика или группы урока.
    pub board_url: Option<String>,
    /// Отметка о посещении; `None`, пока репетитор не отметил.
    pub attendance: Option<Attendance>,
    /// Срок сдачи ДЗ (UTC); `None` — срок не задан.
    pub homework_due: Option<DateTime<Utc>>,
}

/// Кем делает принявшего приглашение: учеником или родителем.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum InviteKind {
    Student,
    Parent,
}

/// Приглашение по ссылке `t.me/<бот>?start=<token>`.
#[derive(Debug, Clone, FromRow)]
pub struct Invite {
    pub id: i64,
    /// В базе хранится только SHA-256 токена, не сам токен.
    pub token_hash: String,
    /// Имя и заметка для карточки будущего ученика или родителя.
    pub name: String,
    pub note: Option<String>,
    /// Кем делает принявшего: учеником или родителем.
    pub kind: InviteKind,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Telegram id того, кто принял приглашение; `None`, пока не принято.
    pub used_by: Option<i64>,
}

/// Одноразовая ссылка входа в браузере: бот создаёт её по `/start weblogin`.
#[derive(Debug, Clone, FromRow)]
pub struct WebLogin {
    /// В базе хранится только SHA-256 токена, не сам токен.
    pub token_hash: String,
    pub user_id: i64,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
    /// Когда ссылку обменяли на сессию; `None`, пока не использована.
    pub used_at: Option<DateTime<Utc>>,
}

/// Что за материал: текст или файл одного из типов Telegram. `Board` бывает только
/// у задания: описание того, что сделать на доске, без файла.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize)]
#[sqlx(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum MaterialKind {
    Text,
    Document,
    Photo,
    Video,
    Audio,
    Voice,
    Board,
}

/// Материал к уроку: комментарий репетитора или файл с подписью.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Material {
    pub id: i64,
    pub kind: MaterialKind,
    /// Файл в Telegram, `None` у текста. Бот пересылает файл по нему, не скачивая.
    pub file_id: Option<String>,
    /// Текст сообщения или подпись к файлу.
    pub text: Option<String>,
    /// Случайное имя файла на диске, `None` у Telegram-файлов и текста.
    pub path: Option<String>,
    /// Исходное имя файла из браузера.
    pub filename: Option<String>,
    pub mime: Option<String>,
    pub size: Option<i64>,
}

/// Работа ученика к уроку: материал плюс имя ученика (JOIN students).
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Work {
    pub id: i64,
    pub kind: MaterialKind,
    pub file_id: Option<String>,
    pub text: Option<String>,
    /// Случайное имя файла на диске, `None` у Telegram-файлов и текста.
    pub path: Option<String>,
    pub filename: Option<String>,
    pub mime: Option<String>,
    pub size: Option<i64>,
    pub student_name: String,
    /// Комментарий репетитора к работе; `None`, пока не оставлен.
    pub comment: Option<String>,
}

impl From<&Work> for Material {
    fn from(work: &Work) -> Material {
        Material {
            id: work.id,
            kind: work.kind,
            file_id: work.file_id.clone(),
            text: work.text.clone(),
            path: work.path.clone(),
            filename: work.filename.clone(),
            mime: work.mime.clone(),
            size: work.size,
        }
    }
}

/// Чем станет следующее сообщение: материал, ссылка на трансляцию или доску, задание ДЗ,
/// задание на доске, работа ученика или длительность урока.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum DraftKind {
    Materials,
    Link,
    BoardLink,
    Homework,
    Board,
    Submission,
    Duration,
}

/// Папка библиотеки тестов репетитора.
#[derive(Debug, Clone, FromRow)]
pub struct TestFolder {
    pub id: i64,
    pub name: String,
}

/// Тест из библиотеки репетитора: SurveyJS JSON и правильные ответы отдельно.
#[derive(Debug, Clone, FromRow)]
pub struct Test {
    pub id: i64,
    pub title: String,
    /// SurveyJS JSON, который собирает конструктор.
    pub json: String,
    /// Правильные ответы для автопроверки: {"q1": "value", "q2": ["a", "b"]}.
    pub answers: String,
    /// Разрешены ли повторные сдачи до проверки.
    pub allow_retakes: bool,
    /// Разрешено ли приостановить прохождение с сохранением ответов.
    pub pausable: bool,
    /// Папка библиотеки; `None` — «Без папки».
    pub folder_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

/// Назначение теста ученику: снимок json+answers на момент назначения.
#[derive(Debug, Clone, FromRow)]
pub struct TestAssignment {
    pub id: i64,
    pub test_id: i64,
    pub student_id: i64,
    /// Урок, к которому привязан тест; `None` — без урока.
    pub lesson_id: Option<i64>,
    pub json: String,
    pub answers: String,
    pub created_at: DateTime<Utc>,
    /// Ответы SurveyJS на момент паузы; `None`, пока паузы не было и после сдачи.
    pub draft: Option<String>,
    /// Время паузы (UTC); `None`, когда тест не на паузе.
    pub paused_at: Option<DateTime<Utc>>,
    /// Версия попытки: пауза, продолжение и сдача поднимают её на единицу.
    pub attempt_version: i64,
    /// Случайная метка строки. `id` — rowid без AUTOINCREMENT и после
    /// удаления выдаётся заново, а метка у новой строки уже другая.
    pub attempt_token: String,
}

/// Идентичность строки назначения для запросов записи. Одного `id` мало:
/// после удаления SQLite выдаёт его новой строке того же ученика, поэтому
/// клиент возвращает ещё случайную метку, которую видела его загрузка.
#[derive(Debug, Clone)]
pub struct AssignmentIdentity {
    pub token: String,
}

impl AssignmentIdentity {
    /// Совпадает ли прочитанная строка с этой идентичностью.
    pub fn matches(&self, assignment: &TestAssignment) -> bool {
        self.token == assignment.attempt_token
    }
}

impl TestAssignment {
    /// Идентичность строки для обратной проверки при записи.
    pub fn identity(&self) -> AssignmentIdentity {
        AssignmentIdentity {
            token: self.attempt_token.clone(),
        }
    }
}

/// Почему паузу, продолжение или сдачу нельзя выполнить как есть.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptRefusal {
    /// Тест не помечен как допускающий паузу.
    NotPausable,
    /// Тест уже на паузе; сначала нужно продолжить.
    Paused,
    /// Попытки закрыты: сдача уже была, пересдачи не разрешены.
    Closed,
    /// Последняя сдача проверена репетитором.
    Reviewed,
    /// Версия попытки в запросе устарела.
    Changed,
    /// Назначение исчезло или больше не принадлежит этому ученику.
    Missing,
}

/// Состояние сдачи теста.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum SubmissionStatus {
    Submitted,
    Reviewed,
}

/// Сдача теста: данные SurveyJS, автопроверка и оценка репетитора.
#[derive(Debug, Clone, FromRow)]
pub struct TestSubmission {
    pub id: i64,
    pub assignment_id: i64,
    /// JSON данных SurveyJS.
    pub answers: String,
    /// Верные ответы на вопросы с выбором; `None`, если таких вопросов нет.
    pub auto_score: Option<i64>,
    pub auto_total: Option<i64>,
    pub grade: Option<String>,
    pub comment: Option<String>,
    pub status: SubmissionStatus,
    pub submitted_at: DateTime<Utc>,
    pub reviewed_at: Option<DateTime<Utc>>,
}

/// Файл, загруженный учеником при ответе на вопрос теста.
#[derive(Debug, Clone, FromRow)]
pub struct TestUpload {
    pub id: i64,
    pub assignment_id: i64,
    /// Имя вопроса SurveyJS.
    pub question: String,
    /// Исходное имя файла.
    pub filename: String,
    pub mime: String,
    pub size: i64,
    /// Случайное имя файла на диске.
    pub path: String,
    pub created_at: DateTime<Utc>,
}

/// Назначение с названием теста, именем ученика и последней сдачей:
/// для списков результатов репетитора и «моих тестов» ученика.
#[derive(Debug, Clone, FromRow)]
pub struct AssignmentInfo {
    pub id: i64,
    pub test_id: i64,
    pub student_id: i64,
    pub lesson_id: Option<i64>,
    /// Название библиотечного теста.
    pub title: String,
    pub student_name: String,
    pub allow_retakes: bool,
    /// Разрешена ли пауза в библиотечном тесте на момент чтения.
    pub pausable: bool,
    /// Начало привязанного урока; `None` без урока.
    pub lesson_start: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    /// Статус последней сдачи; `None`, если сдачи ещё не было.
    pub status: Option<SubmissionStatus>,
    pub auto_score: Option<i64>,
    pub auto_total: Option<i64>,
    pub grade: Option<String>,
    /// Комментарий проверки последней сдачи; `None`, если не оставлен.
    pub comment: Option<String>,
    pub submitted_at: Option<DateTime<Utc>>,
}

/// Заметка репетитора об ученике в ленте комментариев.
#[derive(Debug, Clone, FromRow)]
pub struct StudentComment {
    pub id: i64,
    pub student_id: i64,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

/// Счёт за пакет занятий: ручная запись репетитора об оплате.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Payment {
    pub id: i64,
    pub student_id: i64,
    /// Серия уроков, к которой привязан счёт; `None` — без серии.
    pub series_id: Option<i64>,
    /// Урок, за который выставлен счёт (per_lesson); None — пакетный счёт.
    pub lesson_id: Option<i64>,
    /// Число занятий в пакете.
    pub lessons: i64,
    /// Сумма в целых рублях.
    pub amount: i64,
    /// Срок оплаты: локальная дата репетитора.
    pub due: NaiveDate,
    pub paid: bool,
    /// Когда отметили оплаченным (UTC); `None`, пока не оплачен.
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

/// Статистика оплат: оплачено за месяц `paid_at` (границы в UTC передаёт сервис)
/// и не оплачено сейчас, без периода. Убранные из списка ученики тоже считаются.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct PaymentStats {
    pub paid_count: i64,
    pub paid_amount: i64,
    pub unpaid_count: i64,
    pub unpaid_amount: i64,
}

/// Серия уроков для формы создания счёта: только активные уроки.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct SeriesOption {
    pub series_id: i64,
    /// Имя ученика или `👥 <группа>`.
    pub title: String,
    /// Число активных уроков серии, прошлых и будущих.
    pub lessons: i64,
    /// Начало самого раннего активного урока (UTC); местную дату берёт сервис.
    pub first: DateTime<Utc>,
}

/// Счёт, о котором, возможно, пора напомнить: поля счёта, Telegram id ученика
/// и самое близкое к сроку уже отправленное напоминание, в днях.
#[derive(Debug, Clone, FromRow)]
pub struct PaymentReminder {
    pub id: i64,
    pub student_id: i64,
    pub series_id: Option<i64>,
    /// Урок, за который выставлен счёт (per_lesson); None — пакетный счёт.
    pub lesson_id: Option<i64>,
    pub lessons: i64,
    pub amount: i64,
    pub due: NaiveDate,
    pub paid: bool,
    pub paid_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
    pub user_id: i64,
    pub sent_days: Option<i64>,
}

/// Кто загрузил чек: ученик или родитель. DB/JSON: 'student' | 'parent'.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize, serde::Deserialize)]
#[sqlx(rename_all = "lowercase")]
#[serde(rename_all = "lowercase")]
pub enum ReceiptRole {
    Student,
    Parent,
}

/// Чек об оплате счёта: файл на диске, загруженный учеником или родителем.
/// Чеков на счёт может быть несколько; загрузка не отмечает счёт оплаченным.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct PaymentReceipt {
    pub id: i64,
    pub payment_id: i64,
    /// Случайное имя файла на диске.
    pub path: String,
    /// Исходное имя файла из браузера.
    pub filename: String,
    pub mime: String,
    pub size: i64,
    pub uploader_role: ReceiptRole,
    pub uploader_id: i64,
    pub created_at: DateTime<Utc>,
}

/// Реквизиты репетитора для оплаты: телефон и QR-код на диске. Единственная
/// строка `id = 1`; отсутствие строки читается как все поля `None`.
/// QR-поля либо все `None`, либо все заданы (CHECK в базе).
#[derive(Debug, Clone, Default, PartialEq, Eq, FromRow)]
pub struct PaymentSettings {
    pub phone: Option<String>,
    pub qr_path: Option<String>,
    pub qr_filename: Option<String>,
    pub qr_mime: Option<String>,
    pub qr_size: Option<i64>,
}

/// Настройки расписания репетитора: значения в форматах env. Единственная
/// строка `id = 1`; время — ЧЧ:ММ, списки — через запятую, уже отсортированы
/// и без повторов. Конверсию в `BehaviorSettings` делает `config.rs`.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct AppSettings {
    pub digest_time: Option<String>,       // "ЧЧ:ММ" или NULL
    pub timezone: String,                  // "Europe/Moscow"
    pub work_start: String,                // "ЧЧ:ММ"
    pub work_end: String,                  // "ЧЧ:ММ"
    pub step_minutes: i64,
    pub lesson_minutes: i64,
    pub reminder_minutes: String,          // "5,30,1440" — уже отсортировано
    pub payment_reminder_days: String,     // "1,3"
    pub homework_reminder_hours: String,   // "3,24"
}

/// Предупреждение ученика «не смогу» об уроке; одно на пару (урок, ученик).
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct LessonWarning {
    pub lesson_id: i64,
    pub student_id: i64,
    pub warned_at: DateTime<Utc>,
}

/// Причина строки журнала списаний. Пары причина/delta фиксированы планом:
/// attended −1, absence_burn −1, paid −1, pending 0, forgiven 0, manual ±1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type, serde::Serialize, serde::Deserialize)]
#[sqlx(rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum ConsumptionReason {
    Attended,
    AbsenceBurn,
    Paid,
    Manual,
    Forgiven,
    Pending,
}

/// Строка журнала списаний: автоматическая (урок задан) или ручная правка.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Consumption {
    pub id: i64,
    pub payment_id: i64,
    /// Урок автоматической строки; None у ручной правки.
    pub lesson_id: Option<i64>,
    pub student_id: i64,
    pub delta: i64,
    pub reason: ConsumptionReason,
    pub created_at: DateTime<Utc>,
}

/// Строка журнала с началом урока для истории списаний ученика.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ConsumptionHistory {
    pub id: i64,
    pub payment_id: i64,
    pub lesson_id: Option<i64>,
    pub student_id: i64,
    pub delta: i64,
    pub reason: ConsumptionReason,
    pub created_at: DateTime<Utc>,
    /// Начало урока (LEFT JOIN lessons); None у ручных строк.
    pub lesson_start: Option<DateTime<Utc>>,
}

/// Очередь «списать или простить»: pending-строка с именем ученика и уроком.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct PendingConsumption {
    pub id: i64,
    pub student_id: i64,
    pub student_name: String,
    pub lesson_id: i64,
    pub lesson_start: DateTime<Utc>,
    /// Имя ученика или `👥 <группа>`.
    pub lesson_title: String,
    pub created_at: DateTime<Utc>,
}

/// Кандидат для фонового автосписания: прошедший отмеченный урок × активный
/// участник в режиме package, без строки журнала.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct ConsumptionCandidate {
    pub lesson_id: i64,
    pub student_id: i64,
    pub student_name: String,
    pub lesson_title: String,
    pub starts_at: DateTime<Utc>,
    pub attendance: Attendance,
    /// Есть предупреждение «не смогу» по этому уроку и ученику.
    pub warned: bool,
}

/// Сдача ДЗ одним активным получателем урока: `submitted_at` — `None`, пока не сдал.
#[derive(Debug, Clone, FromRow)]
pub struct HomeworkStudentStatus {
    pub student_id: i64,
    pub user_id: i64,
    pub name: String,
    pub submitted_at: Option<DateTime<Utc>>,
}

/// Урок и ученик, которым, возможно, пора напомнить о ДЗ: `sent_hours` — самое
/// близкое к сроку уже отправленное напоминание, в часах.
#[derive(Debug, Clone, FromRow)]
pub struct HomeworkReminder {
    pub lesson_id: i64,
    pub student_id: i64,
    pub user_id: i64,
    pub title: String,
    pub starts_at: DateTime<Utc>,
    pub due: DateTime<Utc>,
    pub sent_hours: Option<i64>,
}

/// Урок с истёкшим сроком ДЗ для уведомления репетитора: `not_submitted` — число
/// активных получателей без сдачи (может быть 0).
#[derive(Debug, Clone, FromRow)]
pub struct HomeworkOverdue {
    pub lesson_id: i64,
    pub title: String,
    pub starts_at: DateTime<Utc>,
    pub due: DateTime<Utc>,
    pub not_submitted: i64,
}

/// Урок с ДЗ для обзора репетитора и сводки: `due` — `None`, если срок не задан.
#[derive(Debug, Clone, FromRow)]
pub struct HomeworkLesson {
    pub lesson_id: i64,
    pub title: String,
    pub starts_at: DateTime<Utc>,
    pub due: Option<DateTime<Utc>>,
}

/// Кабинет репетитора; `id` — id этого же пользователя, поэтому второй кабинет
/// невозможен. `activated_at` пуст, пока кабинет не подтверждён.
#[derive(Debug, Clone, FromRow)]
pub struct Tutor {
    pub id: i64,
    pub name: String,
    pub status: TutorStatus,
    pub created_at: DateTime<Utc>,
    pub activated_at: Option<DateTime<Utc>>,
}

/// Результат создания кабинета: повтор владельца — `created = false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Workspace {
    pub tutor: i64,
    pub created: bool,
}

/// Шаг мастера регистрации: имя кабинета, часовой пояс, подтверждение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum SignupStage {
    Name,
    Timezone,
    Confirm,
}

/// Черновик регистрации из чата; живёт в глобальной `signup_drafts` до срока.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct SignupDraft {
    pub name: Option<String>,
    pub timezone: Option<String>,
    pub stage: SignupStage,
    /// Сообщение, чьи кнопки принадлежат этому шагу: нажатие из другого
    /// сообщения не двигает черновик.
    pub prompt_message_id: Option<i64>,
    /// Одноразовая ревизия попытки в hex: новое начало получает новую, поэтому
    /// кнопки прежней попытки не действуют, даже если их сообщение то же самое.
    pub revision: Option<String>,
}

/// Состояние кабинета: активный обслуживается, приостановленный — нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum TutorStatus {
    Active,
    Suspended,
}

/// Роль одна на id; ученик и родитель — членство в кабинете, а не запись.
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[sqlx(rename_all = "lowercase")]
pub enum AccountRole {
    Tutor,
    Student,
    Parent,
}

/// Личные колонки роли отдельной записью: `User` собирается множеством
/// структурных литералов, и поля роли в него добавлять нельзя. `legacy_ambiguous`
/// помечает старую базу, где у id есть и ученик, и родитель.
#[derive(Debug, Clone, FromRow)]
pub struct UserRole {
    pub role: Option<AccountRole>,
    pub legacy_ambiguous: bool,
    pub active_tutor_id: Option<i64>,
}

/// Отказ выдать роль: у id уже другая роль или старая неоднозначная пара.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleConflict {
    /// У пользователя уже другая роль.
    Existing(AccountRole),
    /// Старая пара «ученик + родитель»: роль назначает поддержка.
    LegacyAmbiguous,
}

impl std::fmt::Display for RoleConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RoleConflict::Existing(role) => {
                write!(f, "role_conflict: у пользователя уже роль {role:?}")
            }
            RoleConflict::LegacyAmbiguous => write!(
                f,
                "role_conflict: у пользователя есть и ученик, и родитель — решает поддержка"
            ),
        }
    }
}

impl std::error::Error for RoleConflict {}

/// Отказ создать кабинет: ответ пользователю, а не сбой базы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignupRefusal {
    ExistingRole,
    LegacyAmbiguous,
    Membership,
    Suspended,
    InvalidName,
    InvalidTimezone(String),
}

impl SignupRefusal {
    /// Текст отказа пользователю. Для 403-отказов берётся из `forbidden_text()`:
    /// один источник и для ответа, и для проверки ветки.
    pub fn text(&self) -> String {
        match self {
            SignupRefusal::InvalidName => {
                "Название кабинета — от 1 до 80 символов".to_string()
            }
            SignupRefusal::InvalidTimezone(text) => text.clone(),
            SignupRefusal::ExistingRole
            | SignupRefusal::LegacyAmbiguous
            | SignupRefusal::Membership
            | SignupRefusal::Suspended => self
                .forbidden_text()
                .expect("403-отказ обязан иметь текст")
                .to_string(),
        }
    }

    /// 403-текст отказа; `None` у ошибки проверки запроса (422).
    pub fn forbidden_text(&self) -> Option<&'static str> {
        match self {
            SignupRefusal::ExistingRole => Some("У вас уже есть роль в сервисе"),
            SignupRefusal::LegacyAmbiguous => {
                Some("Учётную запись нужно проверить в поддержке")
            }
            SignupRefusal::Membership => Some("Вы уже записаны к репетитору"),
            SignupRefusal::Suspended => Some("Кабинет приостановлен. Напишите поддержке"),
            SignupRefusal::InvalidName | SignupRefusal::InvalidTimezone(_) => None,
        }
    }
}
