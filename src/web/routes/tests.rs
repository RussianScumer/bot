//! Тесты: библиотека и назначения репетитора, сдачи и файлы ученика.
use crate::{
    bot::role::Role,
    config::Config,
    db::{Db, FolderMove, ViewerId},
    models::{
        AssignmentIdentity, AssignmentInfo, Student, SubmissionStatus, Test, TestAssignment,
        TestSubmission, TestUpload, Who,
    },
    service::{self, Refusal, now_utc},
    storage,
    web::{
        AppState,
        auth::{self, Caller, StudentCaller, Tutor},
        dto::{local, LessonDto, ViewerTz, WhoDto},
        error::ApiError,
        extract::{ApiJson, ApiPath, ApiQuery, BAD_REQUEST, double_option},
    },
};
use axum::{
    Json,
    body::Body,
    extract::{DefaultBodyLimit, Multipart, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::NaiveDateTime;
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::io::ReaderStream;

/// Тест в списке библиотеки: без JSON, зато со счётчиками.
#[derive(Serialize)]
pub struct TestListItem {
    id: i64,
    title: String,
    questions: i64,
    assignments: i64,
    allow_retakes: bool,
    /// Папка библиотеки; `null` — без папки.
    folder_id: Option<i64>,
    created_at: NaiveDateTime,
}

/// Полный тест для конструктора.
#[derive(Serialize)]
pub struct TestFull {
    id: i64,
    title: String,
    json: Value,
    answers: Value,
    allow_retakes: bool,
    pausable: bool,
    created_at: NaiveDateTime,
}

impl TestFull {
    fn new(config: &crate::config::Config, test: &Test) -> Result<Self, ApiError> {
        Ok(TestFull {
            id: test.id,
            title: test.title.clone(),
            json: serde_json::from_str(&test.json)?,
            answers: serde_json::from_str(&test.answers)?,
            allow_retakes: test.allow_retakes,
            pausable: test.pausable,
            created_at: config.local(test.created_at),
        })
    }
}

/// Папка библиотеки тестов.
#[derive(Serialize)]
pub struct TestFolderDto {
    id: i64,
    name: String,
}

#[derive(Deserialize)]
pub struct FolderBody {
    name: String,
}

#[derive(Deserialize)]
pub struct FolderRef {
    /// Присутствующий `null` — «Без папки»; пропущенное поле не принимается.
    #[serde(default, deserialize_with = "double_option")]
    folder_id: Option<Option<i64>>,
}

/// Пустое название папки.
pub const NO_FOLDER_NAME: &str = "Укажите название папки";
/// Слишком длинное название папки.
pub const LONG_FOLDER_NAME: &str = "Название папки — от 1 до 80 символов";
/// Папка с таким названием (без учёта регистра) уже есть в кабинете.
pub const FOLDER_TAKEN: &str = "Папка с таким названием уже есть";
/// Папки нет или она чужая.
pub const FOLDER_NOT_FOUND: &str = "Папка не найдена";

/// Название папки длиннее этого числа символов не принимается.
const FOLDER_NAME_MAX: usize = 80;

/// Имя папки без пробелов по краям; пустое и слишком длинное — отказ.
fn checked_folder_name(raw: &str) -> Result<String, ApiError> {
    let name = raw.trim();
    if name.is_empty() {
        return Err(Refusal::Invalid(NO_FOLDER_NAME.to_string()).into());
    }
    if name.chars().count() > FOLDER_NAME_MAX {
        return Err(Refusal::Invalid(LONG_FOLDER_NAME.to_string()).into());
    }
    Ok(name.to_string())
}

/// Назначение в списках: статус и итог последней сдачи.
#[derive(Serialize)]
pub struct AssignmentDto {
    id: i64,
    test_id: i64,
    title: String,
    student_id: i64,
    student_name: String,
    lesson_id: Option<i64>,
    lesson_start: Option<NaiveDateTime>,
    allow_retakes: bool,
    /// assigned | submitted | reviewed
    status: &'static str,
    auto_score: Option<i64>,
    auto_total: Option<i64>,
    grade: Option<String>,
    /// Комментарий проверки последней сдачи; null, если не оставлен.
    comment: Option<String>,
    created_at: NaiveDateTime,
    submitted_at: Option<NaiveDateTime>,
}

impl AssignmentDto {
    pub fn new(config: &crate::config::Config, info: &AssignmentInfo) -> Self {
        Self::new_in(config.behavior().timezone, info)
    }

    /// `lesson_start`, `created_at` and `submitted_at` in `tz`. A parent viewing a
    /// child's assignment passes the parent's own zone.
    pub fn new_in(tz: Tz, info: &AssignmentInfo) -> Self {
        AssignmentDto {
            id: info.id,
            test_id: info.test_id,
            title: info.title.clone(),
            student_id: info.student_id,
            student_name: info.student_name.clone(),
            lesson_id: info.lesson_id,
            lesson_start: info.lesson_start.map(|at| local(tz, at)),
            allow_retakes: info.allow_retakes,
            status: match info.status {
                None => "assigned",
                Some(SubmissionStatus::Submitted) => "submitted",
                Some(SubmissionStatus::Reviewed) => "reviewed",
            },
            auto_score: info.auto_score,
            auto_total: info.auto_total,
            grade: info.grade.clone(),
            comment: info.comment.clone(),
            created_at: local(tz, info.created_at),
            submitted_at: info.submitted_at.map(|at| local(tz, at)),
        }
    }
}

/// Сдача: данные SurveyJS, автопроверка и оценка.
#[derive(Serialize)]
pub struct SubmissionDto {
    id: i64,
    answers: Value,
    auto_score: Option<i64>,
    auto_total: Option<i64>,
    grade: Option<String>,
    comment: Option<String>,
    status: &'static str,
    submitted_at: NaiveDateTime,
    reviewed_at: Option<NaiveDateTime>,
}

impl SubmissionDto {
    fn new(config: &crate::config::Config, submission: &TestSubmission) -> Result<Self, ApiError> {
        Self::new_in(config.behavior().timezone, submission)
    }

    /// `submitted_at`/`reviewed_at` in `tz`.
    fn new_in(tz: Tz, submission: &TestSubmission) -> Result<Self, ApiError> {
        Ok(SubmissionDto {
            id: submission.id,
            answers: serde_json::from_str(&submission.answers)?,
            auto_score: submission.auto_score,
            auto_total: submission.auto_total,
            grade: submission.grade.clone(),
            comment: submission.comment.clone(),
            status: match submission.status {
                SubmissionStatus::Submitted => "submitted",
                SubmissionStatus::Reviewed => "reviewed",
            },
            submitted_at: local(tz, submission.submitted_at),
            reviewed_at: submission.reviewed_at.map(|at| local(tz, at)),
        })
    }
}

/// Загруженный файл ответа.
#[derive(Serialize)]
pub struct UploadDto {
    id: i64,
    question: String,
    filename: String,
    mime: String,
    size: i64,
    url: String,
}

impl From<&TestUpload> for UploadDto {
    fn from(upload: &TestUpload) -> Self {
        UploadDto {
            id: upload.id,
            question: upload.question.clone(),
            filename: upload.filename.clone(),
            mime: upload.mime.clone(),
            size: upload.size,
            url: format!("/api/uploads/{}", upload.id),
        }
    }
}

/// Состояние попытки: пауза, версия для защиты от устаревших вкладок и
/// черновик ответов (только владельцу-ученику).
#[derive(Serialize)]
pub struct AttemptDto {
    /// Метка строки назначения: `id` переиспользуется после удаления,
    /// поэтому клиент возвращает её при записи.
    token: String,
    pausable: bool,
    paused_at: Option<NaiveDateTime>,
    version: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    draft: Option<Value>,
}

impl AttemptDto {
    /// `pausable` — живой флаг теста; уже начатая пауза остаётся доступной,
    /// даже если репетитор снял флаг. `show_draft` — только для владельца.
    fn new(
        tz: Tz,
        pausable: bool,
        assignment: &TestAssignment,
        show_draft: bool,
    ) -> Result<Self, ApiError> {
        Ok(AttemptDto {
            token: assignment.attempt_token.clone(),
            pausable: pausable || assignment.paused_at.is_some(),
            paused_at: assignment.paused_at.map(|at| local(tz, at)),
            version: assignment.attempt_version,
            draft: if show_draft {
                assignment
                    .draft
                    .as_deref()
                    .map(serde_json::from_str)
                    .transpose()?
            } else {
                None
            },
        })
    }
}

/// Детали назначения: снимок опроса, сдача и файлы.
/// Правильные ответы (`answers`) получает только репетитор; ожидаемые ответы
/// точных вопросов (`typed_answers`) ученик и родитель видят после сдачи.
#[derive(Serialize)]
pub struct AssignmentDetail {
    assignment: AssignmentDto,
    json: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    answers: Option<Value>,
    /// Ожидаемые ответы точных вопросов: ученику и родителю только после сдачи.
    #[serde(skip_serializing_if = "Option::is_none")]
    typed_answers: Option<Value>,
    submission: Option<SubmissionDto>,
    uploads: Vec<UploadDto>,
    attempt: AttemptDto,
}

#[derive(Serialize)]
pub struct MyTests {
    tests: Vec<AssignmentDto>,
}

#[derive(Serialize)]
pub struct Results {
    title: String,
    assignments: Vec<AssignmentDto>,
}

#[derive(Serialize)]
pub struct LessonTests {
    /// Подпись и начало урока: экрану не нужен отдельный запрос урока.
    title: String,
    start: NaiveDateTime,
    tests: Vec<AssignmentDto>,
}

#[derive(Serialize)]
pub struct AssignResult {
    assignment_ids: Vec<i64>,
    delivered: bool,
}

#[derive(Serialize)]
pub struct UploadResult {
    id: i64,
    url: String,
}

#[derive(serde::Deserialize)]
pub struct TestBody {
    title: String,
    json: Value,
    answers: Value,
    #[serde(default)]
    allow_retakes: bool,
    #[serde(default)]
    pausable: bool,
}

#[derive(serde::Deserialize)]
pub struct AssignBody {
    who: WhoDto,
    #[serde(default)]
    lesson_id: Option<i64>,
    /// Для группы: явный выбор участников; нет — все активные.
    #[serde(default)]
    student_ids: Option<Vec<i64>>,
}

#[derive(serde::Deserialize)]
pub struct SubmitBody {
    answers: Value,
    /// Версия попытки; отсутствует у старого клиента, тогда проверки нет.
    #[serde(default)]
    version: Option<i64>,
    /// Метка строки назначения; старый клиент её не присылает.
    #[serde(default)]
    token: Option<String>,
}

#[derive(serde::Deserialize)]
pub struct PauseBody {
    answers: Value,
    version: i64,
    token: String,
}

#[derive(serde::Deserialize)]
pub struct ResumeBody {
    version: i64,
    token: String,
}

#[derive(serde::Deserialize)]
pub struct ReviewBody {
    grade: String,
    #[serde(default)]
    comment: Option<String>,
}

#[derive(serde::Deserialize)]
pub struct WhoQuery {
    kind: String,
    id: i64,
}

pub async fn list(tutor: Tutor) -> Result<Json<Vec<TestListItem>>, ApiError> {
    let mut out = Vec::new();
    for test in tutor.db.tests().await? {
        let json: Value = serde_json::from_str(&test.json)?;
        out.push(TestListItem {
            id: test.id,
            title: test.title,
            questions: service::tests::question_count(&json),
            assignments: tutor.db.test_assignment_count(test.id).await?,
            allow_retakes: test.allow_retakes,
            folder_id: test.folder_id,
            created_at: tutor.config.local(test.created_at),
        });
    }
    Ok(Json(out))
}

pub async fn create(
    tutor: Tutor,
    ApiJson(body): ApiJson<TestBody>,
) -> Result<(StatusCode, Json<TestFull>), ApiError> {
    let test = service::tests::create(
        &tutor.config,
        &tutor.db,
        &body.title,
        &body.json,
        &body.answers,
        body.allow_retakes,
        body.pausable,
    )
    .await??;
    Ok((
        StatusCode::CREATED,
        Json(TestFull::new(&tutor.config, &test)?),
    ))
}

pub async fn get(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<TestFull>, ApiError> {
    let Some(test) = tutor.db.test_by_id(id).await? else {
        return Err(Refusal::NotFound("Тест не найден").into());
    };
    Ok(Json(TestFull::new(&tutor.config, &test)?))
}

pub async fn update(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TestBody>,
) -> Result<StatusCode, ApiError> {
    service::tests::update(
        &tutor.db,
        id,
        &body.title,
        &body.json,
        &body.answers,
        body.allow_retakes,
        body.pausable,
    )
    .await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::tests::delete(&tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn folders(tutor: Tutor) -> Result<Json<Vec<TestFolderDto>>, ApiError> {
    let folders = tutor
        .db
        .test_folders()
        .await?
        .into_iter()
        .map(|folder| TestFolderDto {
            id: folder.id,
            name: folder.name,
        })
        .collect();
    Ok(Json(folders))
}

pub async fn create_folder(
    tutor: Tutor,
    ApiJson(body): ApiJson<FolderBody>,
) -> Result<(StatusCode, Json<TestFolderDto>), ApiError> {
    let name = checked_folder_name(&body.name)?;
    // Повтор имени (без учёта регистра) ловит уникальный индекс базы.
    let Some(folder) = tutor
        .db
        .create_test_folder(&name, now_utc(&tutor.config))
        .await?
    else {
        return Err(Refusal::Invalid(FOLDER_TAKEN.to_string()).into());
    };
    Ok((
        StatusCode::CREATED,
        Json(TestFolderDto {
            id: folder.id,
            name: folder.name,
        }),
    ))
}

pub async fn set_folder(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<FolderRef>,
) -> Result<StatusCode, ApiError> {
    let Some(folder_id) = body.folder_id else {
        return Err(ApiError::BadRequest(BAD_REQUEST.to_string()));
    };
    match tutor.db.set_test_folder(id, folder_id).await? {
        FolderMove::Moved => Ok(StatusCode::NO_CONTENT),
        FolderMove::TestNotFound => Err(Refusal::NotFound("Тест не найден").into()),
        FolderMove::FolderNotFound => Err(Refusal::NotFound(FOLDER_NOT_FOUND).into()),
    }
}

pub async fn assign(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<AssignBody>,
) -> Result<Json<AssignResult>, ApiError> {
    let assigned = service::tests::assign(
        &state.bot,
        &tutor.config,
        &tutor.db,
        id,
        body.who.into(),
        body.lesson_id,
        body.student_ids,
    )
    .await??;
    Ok(Json(AssignResult {
        assignment_ids: assigned.assignments.iter().map(|a| a.id).collect(),
        delivered: assigned.delivered,
    }))
}

pub async fn results(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Results>, ApiError> {
    let Some(test) = tutor.db.test_by_id(id).await? else {
        return Err(Refusal::NotFound("Тест не найден").into());
    };
    let infos = tutor.db.assignments_for_test(id).await?;
    Ok(Json(Results {
        title: test.title,
        assignments: infos
            .iter()
            .map(|info| AssignmentDto::new(&tutor.config, info))
            .collect(),
    }))
}

/// Effective zone of a caller: a student or parent uses the stored zone of their
/// role record, the tutor keeps the configured one. The tutor never reads the
/// zone column, so shared routes do a single conversion with the tutor fallback.
async fn viewer_zone(config: &Config, db: &Db, role: &Role) -> Result<Tz, ApiError> {
    let fallback = config.behavior().timezone;
    Ok(match role {
        Role::Student(student) => {
            ViewerTz::load(db, fallback, ViewerId::Student(student.id)).await?.tz
        }
        Role::Parent(parent) => {
            ViewerTz::load(db, fallback, ViewerId::Parent(parent.id)).await?.tz
        }
        // A stranger gets 403 before reaching a route that needs the zone.
        Role::Tutor | Role::Stranger => fallback,
    })
}

/// Детали назначения: репетитору с правильными ответами; ученику и родителю
/// только назначения своих детей, без ключа; пояснения скрыты до сдачи.
pub async fn assignment(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<AssignmentDetail>, ApiError> {
    let tutor = matches!(caller.role, Role::Tutor);
    let allowed: Vec<i64> = match &caller.role {
        Role::Tutor => Vec::new(),
        Role::Student(student) => vec![student.id],
        Role::Parent(parent) => caller
            .db
            .children_of_parent(parent.id)
            .await?
            .iter()
            .map(|c| c.id)
            .collect(),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    let Some((info, assignment, submission)) = caller.db.assignment_state(id).await? else {
        return Err(Refusal::NotFound("Тест не найден").into());
    };
    if !tutor && !allowed.contains(&assignment.student_id) {
        return Err(Refusal::NotFound("Тест не найден").into());
    }
    let zone = viewer_zone(&caller.config, &caller.db, &caller.role).await?;
    let show_draft = matches!(&caller.role, Role::Student(s) if s.id == assignment.student_id);
    let uploads = caller.db.uploads_for_assignment(id).await?;
    let mut json: Value = serde_json::from_str(&assignment.json)?;
    // До сдачи ученик и родитель не видят пояснения; после любой сдачи и репетитору — полный JSON.
    if !tutor && submission.is_none() {
        service::tests::strip_explanations(&mut json);
    }
    // После сдачи ученик и родитель видят ожидаемые ответы точных вопросов,
    // но не ключ выбора: он остаётся только у репетитора.
    let typed_answers = if !tutor && submission.is_some() {
        let key: Value = serde_json::from_str(&assignment.answers)?;
        let typed = service::tests::typed_key(&json, &key);
        if typed.as_object().is_some_and(|m| !m.is_empty()) { Some(typed) } else { None }
    } else {
        None
    };
    Ok(Json(AssignmentDetail {
        assignment: AssignmentDto::new_in(zone, &info),
        json,
        answers: if tutor { Some(serde_json::from_str(&assignment.answers)?) } else { None },
        typed_answers,
        submission: submission
            .as_ref()
            .map(|s| SubmissionDto::new_in(zone, s))
            .transpose()?,
        uploads: uploads.iter().map(UploadDto::from).collect(),
        attempt: AttemptDto::new(zone, info.pausable, &assignment, show_draft)?,
    }))
}

pub async fn review(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<ReviewBody>,
) -> Result<Json<SubmissionDto>, ApiError> {
    let submission = service::tests::review(
        &state.bot,
        &tutor.config,
        &tutor.db,
        id,
        &body.grade,
        body.comment.as_deref(),
    )
    .await??;
    Ok(Json(SubmissionDto::new(&tutor.config, &submission)?))
}

pub async fn unassign(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::tests::unassign(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn my_tests(
    caller: StudentCaller,
) -> Result<Json<MyTests>, ApiError> {
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    let infos = caller.db.assignments_for_student(caller.student.id).await?;
    Ok(Json(MyTests {
        tests: infos
            .iter()
            .map(|info| AssignmentDto::new_in(viewer.tz, info))
            .collect(),
    }))
}

pub async fn submit(
    State(state): State<AppState>,
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<SubmitBody>,
) -> Result<Json<SubmissionDto>, ApiError> {
    // The zone is read before the mutation: the success path then gains no
    // fallible read after it, a failed read never leaves a stored submission
    // unrendered, and 409/422 keep their status.
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    // Старый клиент не присылает метку строки; тогда защищает чтение сервиса.
    let identity = body.token.map(|token| AssignmentIdentity { token });
    let submission = service::tests::submit(
        &state.bot,
        &caller.config,
        &caller.db,
        &caller.student,
        id,
        identity,
        body.answers,
        body.version,
    )
    .await??;
    Ok(Json(SubmissionDto::new_in(viewer.tz, &submission)?))
}

/// Пауза: сохраняет ответы и скрывает вопросы. Версия приходит из деталей.
pub async fn pause(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<PauseBody>,
) -> Result<Json<AttemptDto>, ApiError> {
    // Зона читается до записи, как в submit: ответ не теряет ни 409, ни 422.
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    let (assignment, pausable) = service::tests::pause(
        &caller.config,
        &caller.db,
        &caller.student,
        id,
        AssignmentIdentity {
            token: body.token.clone(),
        },
        body.answers,
        body.version,
    )
    .await??;
    Ok(Json(AttemptDto::new(viewer.tz, pausable, &assignment, true)?))
}

/// Продолжение после паузы: черновик ответов сохраняется до сдачи.
pub async fn resume(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<ResumeBody>,
) -> Result<Json<AttemptDto>, ApiError> {
    let viewer = ViewerTz::load(
        &caller.db,
        caller.config.behavior().timezone,
        ViewerId::Student(caller.student.id),
    )
    .await?;
    let (assignment, pausable) = service::tests::resume(
        &caller.db,
        &caller.student,
        id,
        AssignmentIdentity {
            token: body.token.clone(),
        },
        body.version,
    )
    .await??;
    Ok(Json(AttemptDto::new(viewer.tz, pausable, &assignment, true)?))
}

/// Загрузка файла ответа: multipart с полями `question`, `token` и `file`.
pub async fn upload(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
    mut multipart: Multipart,
) -> Result<Json<UploadResult>, ApiError> {
    let bad = || ApiError::BadRequest("Неверный запрос".into());
    let mut question = None;
    let mut token = None;
    let mut file = None;
    while let Some(field) = multipart.next_field().await.map_err(|_| bad())? {
        match field.name() {
            Some("question") => {
                question = Some(field.text().await.map_err(|_| bad())?);
            }
            Some("token") => {
                token = Some(field.text().await.map_err(|_| bad())?);
            }
            Some("file") => {
                let filename = field.file_name().unwrap_or("файл").to_string();
                let mime = field.content_type().unwrap_or("").to_string();
                let bytes = field.bytes().await.map_err(|_| bad())?;
                file = Some((filename, mime, bytes));
            }
            _ => {}
        }
    }
    let (Some(question), Some((filename, mime, bytes))) = (question, file) else {
        return Err(bad());
    };
    // Старый клиент не присылает метку строки; тогда защищает чтение сервиса.
    let identity = token.map(|token| AssignmentIdentity { token });
    let upload = service::tests::upload(
        &caller.config,
        &caller.db,
        &caller.student,
        id,
        identity,
        &question,
        &filename,
        &mime,
        &bytes,
    )
    .await??;
    Ok(Json(UploadResult {
        id: upload.id,
        url: format!("/api/uploads/{}", upload.id),
    }))
}

/// Отдача файла: репетитору, ученику-владельцу или родителю ребёнка-владельца,
/// потоком с диска.
pub async fn download(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Response, ApiError> {
    let Some(upload) = caller.db.upload(id).await? else {
        return Err(Refusal::NotFound("Файл не найден").into());
    };
    let allowed = match &caller.role {
        Role::Tutor => true,
        Role::Student(student) => caller
            .db
            .assignment(upload.assignment_id)
            .await?
            .is_some_and(|a| a.student_id == student.id),
        Role::Parent(parent) => {
            let children = caller.db.children_of_parent(parent.id).await?;
            caller
                .db
                .assignment(upload.assignment_id)
                .await?
                .is_some_and(|a| children.iter().any(|c| c.id == a.student_id))
        }
        Role::Stranger => false, // Caller не пропускает посторонних
    };
    if !allowed {
        return Err(Refusal::NotFound("Файл не найден").into());
    }
    let path = storage::path(&caller.config.uploads_dir, &upload.path);
    let file = tokio::fs::File::open(&path)
        .await
        .map_err(|_| Refusal::NotFound("Файл не найден"))?;
    let stream = ReaderStream::new(file);
    let mut response = Body::from_stream(stream).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, upload.mime.parse().unwrap_or(header::HeaderValue::from_static("application/octet-stream")));
    headers.insert(
        header::CONTENT_DISPOSITION,
        storage::content_disposition(&upload.filename)
            .parse()
            .unwrap_or(header::HeaderValue::from_static("attachment")),
    );
    headers.insert(header::CONTENT_LENGTH, upload.size.into());
    Ok(response)
}

/// Тесты урока: репетитору все назначения, ученику только свои,
/// родителю — назначения всех его детей, получателей урока.
pub async fn lesson_tests(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<LessonTests>, ApiError> {
    let Some(lesson) = caller.db.lesson(id).await? else {
        return Err(Refusal::NotFound("Урок не найден").into());
    };
    let infos = match &caller.role {
        Role::Tutor => caller.db.assignments_for_lesson(id, None).await?,
        Role::Student(student) => {
            // Метаданные урока не отдаются ученику, которому урок не адресован:
            // чужой урок неотличим от несуществующего.
            let recipients = caller.db.lesson_recipients(id).await?;
            if !recipients.contains(&student.user_id) {
                return Err(Refusal::NotFound("Урок не найден").into());
            }
            caller.db.assignments_for_lesson(id, Some(student.id)).await?
        }
        Role::Parent(parent) => {
            let recipients = caller.db.lesson_recipients(id).await?;
            let children: Vec<Student> = caller
                .db
                .children_of_parent(parent.id)
                .await?
                .into_iter()
                .filter(|c| recipients.contains(&c.user_id))
                .collect();
            if children.is_empty() {
                return Err(Refusal::NotFound("Урок не найден").into());
            }
            let ids: Vec<i64> = children.iter().map(|c| c.id).collect();
            let mut infos = caller.db.assignments_for_lesson(id, None).await?;
            infos.retain(|info| ids.contains(&info.student_id));
            infos
        }
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    let zone = viewer_zone(&caller.config, &caller.db, &caller.role).await?;
    Ok(Json(LessonTests {
        title: lesson.title,
        start: local(zone, lesson.starts_at),
        tests: infos
            .iter()
            .map(|info| AssignmentDto::new_in(zone, info))
            .collect(),
    }))
}

/// Уроки ученика или группы для выбора при назначении теста:
/// активные, начиная с 30 дней назад.
pub async fn target_lessons(
    tutor: Tutor,
    ApiQuery(query): ApiQuery<WhoQuery>,
) -> Result<Json<TargetLessons>, ApiError> {
    let who = match query.kind.as_str() {
        "student" => Who::Student(query.id),
        "group" => Who::Group(query.id),
        _ => return Err(ApiError::BadRequest("Неверный запрос".into())),
    };
    // Чужой или отсутствующий id отвечает 404, а не пустым списком: свой
    // ученик или группа без уроков по-прежнему дают 200. Свой неактивный
    // ученик существует и отдаёт свои прежние уроки.
    let exists = match who {
        Who::Student(id) => tutor.db.student_by_id(id).await?.is_some(),
        Who::Group(id) => tutor.db.group_by_id(id).await?.is_some(),
    };
    if !exists {
        return Err(Refusal::NotFound(match who {
            Who::Student(_) => service::people::STUDENT_GONE,
            Who::Group(_) => service::people::GROUP_GONE,
        })
        .into());
    }
    let from = now_utc(&tutor.config) - chrono::TimeDelta::days(30);
    let lessons = tutor.db.target_lessons_from(who, from).await?;
    let lessons = LessonDto::load_all(&tutor.config, &tutor.db, &lessons, None).await?;
    Ok(Json(TargetLessons { lessons }))
}

#[derive(Serialize)]
pub struct TargetLessons {
    lessons: Vec<LessonDto>,
}

/// Лимит тела загрузки: файл до 20 МБ плюс поля multipart.
pub fn upload_limit() -> DefaultBodyLimit {
    DefaultBodyLimit::max(storage::MAX_SIZE + 1024 * 1024)
}

#[cfg(test)]
mod tests {
    use crate::{
        models::Who,
        storage,
        web::{
            auth::{NO_AUTH, STRANGER, STUDENT_ONLY, TUTOR_ONLY},
            dto::local,
            testing::{
                self, TUTOR_ID, book, book_for, iso, multipart_body, multipart_body_with_identity,
                parent, second_tutor, student, tomorrow,
            },
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono_tz::Asia;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    /// Тест из трёх вопросов: одиночный, множественный, текст с файлом.
    fn survey() -> Value {
        json!({
            "pages": [{"name": "page1", "elements": [
                {"type": "radiogroup", "name": "q1", "title": "Столица?", "isRequired": true,
                 "choices": [{"value": "a", "text": "Париж"}, {"value": "b", "text": "Лондон"}]},
                {"type": "checkbox", "name": "q2", "title": "Чётные?", "isRequired": true,
                 "choices": [{"value": "a", "text": "2"}, {"value": "b", "text": "3"},
                             {"value": "c", "text": "4"}]},
                {"type": "comment", "name": "q3", "title": "Решение", "isRequired": true},
                {"type": "file", "name": "q3_file", "title": "Файл"}
            ]}]
        })
    }

    fn key() -> Value {
        json!({"q1": "a", "q2": ["a", "c"]})
    }

    fn data() -> Value {
        json!({"q1": "a", "q2": ["c", "a"], "q3": "Моё решение"})
    }

    fn test_body() -> Value {
        json!({"title": "Контрольная", "json": survey(), "answers": key()})
    }

    async fn create_test(app: &testing::TestApp) -> i64 {
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            "/api/tests",
            Some(TUTOR_ID),
            Some(test_body()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        body["id"].as_i64().unwrap()
    }

    /// Опрос с пояснениями у трёх вопросов; у файла пояснения нет.
    fn explained_survey() -> Value {
        let mut s = survey();
        s["pages"][0]["elements"][0]["explanation"] = json!("Париж — столица Франции.");
        s["pages"][0]["elements"][1]["explanation"] = json!("Чётные числа: 2 и 4.");
        s["pages"][0]["elements"][2]["explanation"] = json!("Сравните с образцом.");
        s
    }

    #[tokio::test]
    async fn library_crud() {
        let app = testing::app("tests-crud").await;
        let router = &app.router;
        let id = create_test(&app).await;

        // Список со счётчиками.
        let (status, body) =
            testing::call(router, Method::GET, "/api/tests", Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body[0]["id"], id);
        assert_eq!(body[0]["title"], "Контрольная");
        assert_eq!(body[0]["questions"], 3);
        assert_eq!(body[0]["assignments"], 0);
        assert_eq!(body[0]["allow_retakes"], false);

        // Полный тест для конструктора.
        let (status, body) =
            testing::call(router, Method::GET, &format!("/api/tests/{id}"), Some(TUTOR_ID), None)
                .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], survey());
        assert_eq!(body["answers"], key());

        // Обновление.
        let mut changed = test_body();
        changed["title"] = json!("Контрольная 2");
        changed["allow_retakes"] = json!(true);
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &format!("/api/tests/{id}"),
            Some(TUTOR_ID),
            Some(changed),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) =
            testing::call(router, Method::GET, &format!("/api/tests/{id}"), Some(TUTOR_ID), None)
                .await;
        assert_eq!(body["title"], "Контрольная 2");
        assert_eq!(body["allow_retakes"], true);

        // Удаление.
        let (status, _) = testing::call(
            router,
            Method::DELETE,
            &format!("/api/tests/{id}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, body) =
            testing::call(router, Method::GET, &format!("/api/tests/{id}"), Some(TUTOR_ID), None)
                .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
    }

    #[tokio::test]
    async fn library_validation_and_roles() {
        let app = testing::app("tests-validation").await;
        let router = &app.router;
        let bad = (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "Добавьте хотя бы один вопрос"}),
        );
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                "/api/tests",
                Some(TUTOR_ID),
                Some(json!({"title": "Пустой", "json": {"pages": []}, "answers": {}}))
            )
            .await,
            bad
        );
        // Нет правильного ответа.
        let mut no_key = test_body();
        no_key["answers"] = json!({"q1": "a"});
        let (status, _) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(no_key)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        // Пустое название.
        let mut no_title = test_body();
        no_title["title"] = json!("  ");
        let (status, _) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(no_title)).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        // Битое тело.
        let (status, body) = testing::call(
            router,
            Method::POST,
            "/api/tests",
            Some(TUTOR_ID),
            Some(json!({"title": "x"})),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::BAD_REQUEST, json!({"error": "Неверный запрос"}))
        );

        // Роли: ученику и постороннему библиотека закрыта.
        student(&app.state.db, 42, "Иван").await;
        let (status, body) =
            testing::call(router, Method::GET, "/api/tests", Some(42), None).await;
        assert_eq!(
            (status, body),
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        let (status, body) =
            testing::call(router, Method::GET, "/api/tests", Some(777), None).await;
        assert_eq!(
            (status, body),
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        let (status, body) = testing::call(router, Method::GET, "/api/tests", None, None).await;
        assert_eq!(
            (status, body),
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );
    }

    #[tokio::test]
    async fn assign_expands_group_and_keeps_snapshot() {
        let app = testing::app("tests-assign").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let lesson = book(state, Who::Group(group.id), tomorrow(config, 10)).await;
        let id = create_test(&app).await;

        // Группа с уроком: по строке на участника.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "group", "id": group.id}, "lesson_id": lesson})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let ids = body["assignment_ids"].as_array().unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(body["delivered"], false); // dev-бот недостижим

        // Результаты: у обоих «assigned», урок виден.
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/tests/{id}/results"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["title"], "Контрольная");
        let rows = body["assignments"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["status"], "assigned");
        assert_eq!(rows[0]["lesson_id"], lesson);
        assert_eq!(rows[0]["lesson_start"], testing::iso(tomorrow(config, 10)));
        let names: Vec<&str> = rows.iter().map(|r| r["student_name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["Иван", "Пётр"]);

        // Правка библиотеки не меняет снимок назначения.
        let mut changed = test_body();
        changed["title"] = json!("Другая контрольная");
        changed["json"]["pages"][0]["elements"][0]["title"] = json!("Другой вопрос");
        testing::call(
            router,
            Method::PUT,
            &format!("/api/tests/{id}"),
            Some(TUTOR_ID),
            Some(changed),
        )
        .await;
        let assignment_id = ids[0].as_i64().unwrap();
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{assignment_id}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], survey());
        assert_eq!(body["answers"], key());
        assert_eq!(body["assignment"]["title"], "Другая контрольная");

        // Ученику правильные ответы не видны, чужое назначение — 404.
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{assignment_id}"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("answers").is_none());
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{assignment_id}"),
            Some(43),
            None,
        )
        .await;
        // Второе назначение принадлежит Петру, первое — Ивану.
        let second = ids[1].as_i64().unwrap();
        let (status2, _) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{second}"),
            Some(43),
            None,
        )
        .await;
        assert_eq!(status2, StatusCode::OK);
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );

        // Удаление теста с назначениями запрещено.
        let (status, body) = testing::call(
            router,
            Method::DELETE,
            &format!("/api/tests/{id}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест назначен ученикам"}))
        );

        // Чужой урок при назначении — отказ.
        let own_lesson = book(state, Who::Student(ivan.id), tomorrow(config, 12)).await;
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "group", "id": group.id}, "lesson_id": own_lesson})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn submit_review_flow() {
        let app = testing::app("tests-submit").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let _petr = student(&state.db, 43, "Пётр").await;
        let id = create_test(&app).await;
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();
        let submit_uri = format!("/api/assignments/{assignment}/submit");

        // Обязательные вопросы: 422.
        let (status, _) = testing::call(
            router,
            Method::POST,
            &submit_uri,
            Some(42),
            Some(json!({"answers": {"q1": "a"}})),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

        // Верная сдача: 2 из 2, статус submitted.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &submit_uri,
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auto_score"], 2);
        assert_eq!(body["auto_total"], 2);
        assert_eq!(body["status"], "submitted");

        // Повторная сдача без пересдач: 409.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &submit_uri,
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест уже сдан"}))
        );

        // «Мои тесты» ученика показывают статус и итог.
        let (status, body) =
            testing::call(router, Method::GET, "/api/my/tests", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tests"][0]["status"], "submitted");
        assert_eq!(body["tests"][0]["auto_score"], 2);
        assert_eq!(body["tests"][0]["title"], "Контрольная");

        // Проверка репетитором.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5", "comment": "Отлично"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["status"], "reviewed");
        assert_eq!(body["grade"], "5");
        let (_, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{assignment}"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(body["submission"]["comment"], "Отлично");
        assert_eq!(body["assignment"]["status"], "reviewed");

        // Снять назначение со сдачей нельзя.
        let (status, body) = testing::call(
            router,
            Method::DELETE,
            &format!("/api/assignments/{assignment}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест уже сдан"}))
        );

        // Роли: сдавать может только ученик-владелец.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &submit_uri,
            Some(TUTOR_ID),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
        );
        let (status, body) = testing::call(
            router,
            Method::POST,
            &submit_uri,
            Some(43),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        let _ = config;
    }

    #[tokio::test]
    async fn retakes_until_reviewed() {
        let app = testing::app("tests-retakes").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let mut body = test_body();
        body["allow_retakes"] = json!(true);
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();
        let submit_uri = format!("/api/assignments/{assignment}/submit");
        let wrong = json!({"answers": {"q1": "b", "q2": ["a"], "q3": "Решение"}});
        let (status, body) =
            testing::call(router, Method::POST, &submit_uri, Some(42), Some(wrong.clone())).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auto_score"], 0);
        // Пересдача разрешена.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &submit_uri,
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auto_score"], 2);
        // После проверки пересдача закрыта.
        testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "4"})),
        )
        .await;
        let (status, body) =
            testing::call(router, Method::POST, &submit_uri, Some(42), Some(wrong)).await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест уже проверен"}))
        );
    }

    #[tokio::test]
    async fn pausable_pause_flow() {
        let app = testing::app("tests-pause").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let _petr = student(&state.db, 43, "Пётр").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();

        let mut body = test_body();
        body["allow_retakes"] = json!(true);
        body["pausable"] = json!(true);
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        assert_eq!(body["pausable"], true);
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();
        let uri = format!("/api/assignments/{assignment}");
        let pause_uri = format!("/api/assignments/{assignment}/pause");
        let resume_uri = format!("/api/assignments/{assignment}/resume");

        // Новая попытка: пауза разрешена, черновика нет.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["attempt"]["pausable"], true);
        assert_eq!(body["attempt"]["paused_at"], json!(null));
        assert_eq!(body["attempt"]["version"], 0);
        let token = body["attempt"]["token"].as_str().unwrap().to_string();
        // Метка строки возвращается в каждом запросе записи.
        let with_identity = |mut body: Value| {
            body["token"] = json!(token.clone());
            body
        };

        // Пауза сохраняет ответы; версия растёт.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &pause_uri,
            Some(42),
            Some(with_identity(json!({"answers": {"q1": "a"}, "version": 0}))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["pausable"], true);
        assert_eq!(body["version"], 1);
        assert!(body["paused_at"].is_string());
        assert_eq!(body["draft"], json!({"q1": "a"}));

        // Ученик видит черновик; репетитор и родитель — только факт паузы.
        let (_, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(body["attempt"]["draft"], json!({"q1": "a"}));
        assert!(body["attempt"]["paused_at"].is_string());
        for who in [TUTOR_ID, 55] {
            let (status, body) = testing::call(router, Method::GET, &uri, Some(who), None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["attempt"]["version"], 1);
            assert!(body["attempt"]["paused_at"].is_string());
            assert!(body["attempt"].get("draft").is_none());
        }

        // Повтор с устаревшей версией — отказ.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &pause_uri,
            Some(42),
            Some(with_identity(json!({"answers": {"q1": "b"}, "version": 0}))),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест изменился: обновите страницу"}))
        );
        // Устаревшая версия отвечает 409 и при неверных ответах.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &pause_uri,
            Some(42),
            Some(with_identity(json!({"answers": ["a"], "version": 0}))),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест изменился: обновите страницу"}))
        );

        // Снятый флаг не ломает уже начатую паузу: эффективный флаг остаётся.
        let mut off = test_body();
        off["allow_retakes"] = json!(true);
        off["pausable"] = json!(false);
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &format!("/api/tests/{tid}"),
            Some(TUTOR_ID),
            Some(off),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(body["attempt"]["pausable"], true);
        assert_eq!(body["attempt"]["draft"], json!({"q1": "a"}));

        // Продолжение работает и не теряет черновик; повтор с текущей версией — no-op.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &resume_uri,
            Some(42),
            Some(with_identity(json!({"version": 1}))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["paused_at"], json!(null));
        assert_eq!(body["version"], 2);
        assert_eq!(body["draft"], json!({"q1": "a"}));
        let (status, body) = testing::call(
            router,
            Method::POST,
            &resume_uri,
            Some(42),
            Some(with_identity(json!({"version": 2}))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["version"], 2);
        // Старая версия продолжения — отказ, а не молчаливый повтор.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &resume_uri,
            Some(42),
            Some(with_identity(json!({"version": 1}))),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест изменился: обновите страницу"}))
        );

        // Сдача с текущей версией чистит черновик; старая версия отклоняется.
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/submit"),
            Some(42),
            Some(with_identity(json!({"answers": data(), "version": 2}))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(body["attempt"]["paused_at"], json!(null));
        assert_eq!(body["attempt"]["version"], 3);
        assert!(body["attempt"].get("draft").is_none());
        assert_eq!(body["submission"]["status"], "submitted");
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/submit"),
            Some(42),
            Some(with_identity(json!({"answers": data(), "version": 2}))),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест изменился: обновите страницу"}))
        );
        // Старая версия отвечает 409 и при неверных ответах.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/submit"),
            Some(42),
            Some(with_identity(json!({"answers": ["a"], "version": 2}))),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест изменился: обновите страницу"}))
        );

        // Пауза в пересдаче: файл не загрузить, пока тест на паузе.
        let mut on = test_body();
        on["allow_retakes"] = json!(true);
        on["pausable"] = json!(true);
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &format!("/api/tests/{tid}"),
            Some(TUTOR_ID),
            Some(on),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (status, _) = testing::call(
            router,
            Method::POST,
            &pause_uri,
            Some(42),
            Some(with_identity(json!({"answers": {"q1": "b"}, "version": 3}))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (content_type, bytes) = multipart_body_with_identity(
            "q3_file",
            &token,
            "ответ.pdf",
            "application/pdf",
            b"pdf",
        );
        let (status, _, body) = testing::call_raw(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/upload"),
            Some(42),
            Some(&content_type),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "Тест на паузе: сначала продолжите"})
        );
        // Сдача и проверка оставляют паузу, но продолжение уже закрыто.
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = testing::call(
            router,
            Method::POST,
            &resume_uri,
            Some(42),
            Some(with_identity(json!({"version": 4}))),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Тест уже проверен"}))
        );

        // Пауза не-паузируемого теста — отказ; роли и чужое назначение.
        let plain = create_test(&app).await;
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{plain}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let plain_assignment = body["assignment_ids"][0].as_i64().unwrap();
        let (_, plain_detail) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{plain_assignment}"),
            Some(42),
            None,
        )
        .await;
        let plain_token = plain_detail["attempt"]["token"].as_str().unwrap().to_string();
        let plain_body = |answers: Value, version: i64| {
            json!({
                "answers": answers,
                "version": version,
                "token": plain_token.clone(),
            })
        };
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{plain_assignment}/pause"),
            Some(42),
            Some(plain_body(json!({}), 0)),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::CONFLICT, json!({"error": "Этот тест нельзя приостановить"}))
        );
        for who in [TUTOR_ID, 55] {
            let (status, body) = testing::call(
                router,
                Method::POST,
                &pause_uri,
                Some(who),
                Some(plain_body(json!({}), 0)),
            )
            .await;
            assert_eq!(
                (status, body),
                (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}))
            );
        }
        let (status, body) = testing::call(
            router,
            Method::POST,
            &pause_uri,
            Some(43),
            Some(plain_body(json!({}), 0)),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
    }

    #[tokio::test]
    async fn recreated_assignment_identity_refused() {
        let app = testing::app("tests-recreated").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;

        let mut body = test_body();
        body["allow_retakes"] = json!(true);
        body["pausable"] = json!(true);
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();

        let (_, detail) =
            testing::call(router, Method::GET, &format!("/api/assignments/{assignment}"), Some(42), None)
                .await;
        let token = detail["attempt"]["token"].as_str().unwrap().to_string();
        let pause_uri = format!("/api/assignments/{assignment}/pause");
        let resume_uri = format!("/api/assignments/{assignment}/resume");

        // Удаление и повторное назначение: без AUTOINCREMENT id переиспользуется.
        let (status, _) = testing::call(
            router,
            Method::DELETE,
            &format!("/api/assignments/{assignment}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let recreated = body["assignment_ids"][0].as_i64().unwrap();
        assert_eq!(recreated, assignment);

        let stale = || {
            json!({
                "token": token.clone(),
            })
        };
        let pause_body = |answers: Value, version: i64| {
            let mut body = stale();
            body["answers"] = answers;
            body["version"] = json!(version);
            body
        };
        let resume_body = |version: i64| {
            let mut body = stale();
            body["version"] = json!(version);
            body
        };
        // Снимок старой строки не пишет ни паузу, ни продолжение, ни сдачу.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &pause_uri,
            Some(42),
            Some(pause_body(json!({"q1": "a"}), 0)),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        let (status, body) = testing::call(
            router,
            Method::POST,
            &resume_uri,
            Some(42),
            Some(resume_body(0)),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{recreated}/submit"),
            Some(42),
            Some(pause_body(data(), 0)),
        )
        .await;
        assert_eq!(
            (status, body),
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        let (content_type, bytes) = testing::multipart_body_with_identity(
            "q3_file",
            &token,
            "ответ.pdf",
            "application/pdf",
            b"pdf",
        );
        let (status, _, body) = testing::call_raw(
            router,
            Method::POST,
            &format!("/api/assignments/{recreated}/upload"),
            Some(42),
            Some(&content_type),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"error": "Тест не найден"})
        );

        // Новая попытка не тронута: ни версии, ни черновика, ни сдачи, ни файла.
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{recreated}"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["attempt"]["version"], 0);
        assert_eq!(body["attempt"]["paused_at"], json!(null));
        assert!(body["attempt"].get("draft").is_none());
        assert_eq!(body["submission"], json!(null));
        assert_eq!(body["uploads"], json!([]));
    }

    #[tokio::test]
    async fn explanations_hidden_until_submit() {
        let app = testing::app("tests-explanations").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;

        // Создание с пояснениями и чтение библиотеки: свойство сохраняется.
        let mut body = test_body();
        body["json"] = explained_survey();
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_i64().unwrap();
        let (_, body) =
            testing::call(router, Method::GET, &format!("/api/tests/{id}"), Some(TUTOR_ID), None)
                .await;
        assert_eq!(body["json"], explained_survey());

        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();
        let uri = format!("/api/assignments/{assignment}");

        // До сдачи: пояснений нет нигде — JSON в точности равен опросу без них.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], survey());
        assert!(body.get("answers").is_none());
        assert!(body["submission"].is_null());
        assert_eq!(body["assignment"]["status"], "assigned");

        // Репетитор до сдачи: полный JSON и правильные ответы.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], explained_survey());
        assert_eq!(body["answers"], key());

        // Сдача: статус submitted, пояснения видны ученику.
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("{uri}/submit"),
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], explained_survey());
        assert_eq!(body["submission"]["status"], "submitted");
        assert!(body.get("answers").is_none());

        // Проверка: статус reviewed, пояснения по-прежнему видны.
        testing::call(
            router,
            Method::POST,
            &format!("{uri}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5"})),
        )
        .await;
        let (_, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(body["json"], explained_survey());
        assert_eq!(body["submission"]["status"], "reviewed");
        // Репетитор после проверки: тоже полный JSON.
        let (_, body) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert_eq!(body["json"], explained_survey());
        assert_eq!(body["answers"], key());
    }

    #[tokio::test]
    async fn explanation_snapshot_survives_library_edit() {
        let app = testing::app("tests-expl-snapshot").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let mut body = test_body();
        body["json"] = explained_survey();
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();

        // Правка библиотеки с новым пояснением: обновление принимает свойство.
        let mut changed = test_body();
        changed["title"] = json!("Контрольная 2");
        changed["json"] = explained_survey();
        changed["json"]["pages"][0]["elements"][0]["explanation"] = json!("Новое пояснение.");
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &format!("/api/tests/{id}"),
            Some(TUTOR_ID),
            Some(changed),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, body) =
            testing::call(router, Method::GET, &format!("/api/tests/{id}"), Some(TUTOR_ID), None)
                .await;
        assert_eq!(
            body["json"]["pages"][0]["elements"][0]["explanation"],
            "Новое пояснение."
        );

        // Снимок назначения не изменился: старые пояснения на месте (constraint 10).
        let uri = format!("/api/assignments/{assignment}");
        let (status, body) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], explained_survey());
        assert_eq!(body["assignment"]["title"], "Контрольная 2");
        // Ученик до сдачи видит снимок без пояснений.
        let (_, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(body["json"], survey());
    }

    #[tokio::test]
    async fn typed_answers_reveal_after_submit() {
        let app = testing::app("tests-typed").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();

        // Создание с точным вопросом: маршрут принимает новый тип.
        let typed_json = json!({"pages": [{"name": "page1", "elements": [
            {"type": "radiogroup", "name": "q1", "title": "Столица?", "isRequired": true,
             "choices": [{"value": "a", "text": "Париж"}, {"value": "b", "text": "Лондон"}]},
            {"type": "text", "name": "q2", "title": "Корень?", "isRequired": true,
             "explanation": "Сравните посимвольно."}
        ]}]});
        let typed_key = json!({"q1": "a", "q2": "12,5"});
        let (status, body) = testing::call(
            router,
            Method::POST,
            "/api/tests",
            Some(TUTOR_ID),
            Some(json!({
                "title": "Точный",
                "json": typed_json,
                "answers": typed_key,
                "allow_retakes": true
            })),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();
        let uri = format!("/api/assignments/{assignment}");

        // До сдачи: ученику и родителю нет ни ключа, ни ожидаемых ответов, ни пояснения.
        for who in [42, 55] {
            let (status, body) = testing::call(router, Method::GET, &uri, Some(who), None).await;
            assert_eq!(status, StatusCode::OK);
            assert!(body.get("answers").is_none());
            assert!(body.get("typed_answers").is_none());
            assert!(body["json"]["pages"][0]["elements"][1].get("explanation").is_none());
        }
        // Репетитор до сдачи: полный ключ, поля typed_answers нет.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["answers"], typed_key);
        assert!(body.get("typed_answers").is_none());

        // Сдача с краевым пробелом: точный ответ неверен, 1 из 2.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("{uri}/submit"),
            Some(42),
            Some(json!({"answers": {"q1": "a", "q2": "12,5 "}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auto_score"], 1);
        assert_eq!(body["auto_total"], 2);

        // После сдачи: ученику и родителю только ожидаемый ответ точного вопроса.
        for who in [42, 55] {
            let (status, body) = testing::call(router, Method::GET, &uri, Some(who), None).await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(body["typed_answers"], json!({"q2": "12,5"}));
            assert!(body.get("answers").is_none());
            assert_eq!(
                body["json"]["pages"][0]["elements"][1]["explanation"],
                "Сравните посимвольно."
            );
        }
        // Репетитору по-прежнему полный ключ, без typed_answers.
        let (_, body) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert!(body.get("typed_answers").is_none());
        assert_eq!(body["answers"], typed_key);

        // Пересдача с точным ответом: 2 из 2.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("{uri}/submit"),
            Some(42),
            Some(json!({"answers": {"q1": "a", "q2": "12,5"}})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auto_score"], 2);

        // Тест только с выбором: ответ API не изменился, typed_answers отсутствует.
        let old_id = create_test(&app).await;
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{old_id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let old_assignment = body["assignment_ids"][0].as_i64().unwrap();
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{old_assignment}/submit"),
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["auto_score"], 2);
        assert_eq!(body["auto_total"], 2);
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{old_assignment}"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("typed_answers").is_none());
    }

    #[tokio::test]
    async fn upload_and_download_permissions() {
        let app = testing::app("tests-upload").await;
        let state = &app.state;
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let _petr = student(&state.db, 43, "Пётр").await;
        let id = create_test(&app).await;
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let assignment = body["assignment_ids"][0].as_i64().unwrap();
        let uri = format!("/api/assignments/{assignment}/upload");
        let (content_type, body_bytes) = multipart_body("q3_file", "ответ.pdf", "application/pdf", b"pdf-data");

        // Загрузка владельцем.
        let (status, _, bytes) =
            testing::call_raw(router, Method::POST, &uri, Some(42), Some(&content_type), body_bytes.clone())
                .await;
        assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&bytes));
        let upload: Value = serde_json::from_slice(&bytes).unwrap();
        let upload_id = upload["id"].as_i64().unwrap();
        assert_eq!(upload["url"], format!("/api/uploads/{upload_id}"));

        // Отдача: владельцу и репетитору, чужому — 404.
        let (status, headers, bytes) = testing::call_raw(
            router,
            Method::GET,
            &format!("/api/uploads/{upload_id}"),
            Some(42),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"pdf-data");
        assert_eq!(headers["content-type"], "application/pdf");
        assert!(headers["content-disposition"].to_str().unwrap().contains("filename*=UTF-8''"));
        let (status, _, _) = testing::call_raw(
            router,
            Method::GET,
            &format!("/api/uploads/{upload_id}"),
            Some(TUTOR_ID),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _, bytes) = testing::call_raw(
            router,
            Method::GET,
            &format!("/api/uploads/{upload_id}"),
            Some(43),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body, json!({"error": "Файл не найден"}));

        // Запрещённый тип и неизвестный вопрос.
        let (content_type, exe) = multipart_body("q3_file", "virus.exe", "application/x-msdownload", b"x");
        let (status, _, bytes) =
            testing::call_raw(router, Method::POST, &uri, Some(42), Some(&content_type), exe).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error": storage::BAD_TYPE})
        );
        let (content_type, wrong_q) = multipart_body("q1", "a.pdf", "application/pdf", b"x");
        let (status, _, _) =
            testing::call_raw(router, Method::POST, &uri, Some(42), Some(&content_type), wrong_q).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        // Чужой ученик не загрузит.
        let (content_type, foreign) = multipart_body("q3_file", "a.pdf", "application/pdf", b"x");
        let (status, _, _) =
            testing::call_raw(router, Method::POST, &uri, Some(43), Some(&content_type), foreign).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Файл виден в деталях назначения и переживает сдачу.
        let mut answers = data();
        answers["q3_file"] = json!([{"content": upload["url"], "name": "ответ.pdf"}]);
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{assignment}/submit"),
            Some(42),
            Some(json!({"answers": answers})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/assignments/{assignment}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(body["uploads"][0]["filename"], "ответ.pdf");
        assert_eq!(body["submission"]["answers"]["q3_file"][0]["content"], upload["url"]);
    }

    #[tokio::test]
    async fn lesson_tests_and_counters() {
        let app = testing::app("tests-lesson").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let lesson = book(state, Who::Group(group.id), tomorrow(config, 10)).await;
        let id = create_test(&app).await;
        testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{id}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "group", "id": group.id}, "lesson_id": lesson})),
        )
        .await;

        // Счётчик в карточке урока: репетитору все, ученику свои.
        let (_, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons/{lesson}"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(body["lesson"]["tests"], 2);
        let (_, body) =
            testing::call(router, Method::GET, "/api/my", Some(42), None).await;
        assert_eq!(body["lessons"][0]["tests"], 1);

        // Тесты урока: репетитору оба назначения, ученику своё.
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons/{lesson}/tests"),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tests"].as_array().unwrap().len(), 2);
        let (_, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons/{lesson}/tests"),
            Some(42),
            None,
        )
        .await;
        assert_eq!(body["tests"].as_array().unwrap().len(), 1);
        assert_eq!(body["tests"][0]["student_name"], "Иван");

        // Посторонний ученик не получает метаданные урока: ответ равен
        // несуществующему уроку.
        let outsider = student(&state.db, 44, "Сторож").await;
        let unrelated = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons/{lesson}/tests"),
            Some(outsider.user_id),
            None,
        )
        .await;
        let missing = testing::call(
            router,
            Method::GET,
            "/api/lessons/999999/tests",
            Some(outsider.user_id),
            None,
        )
        .await;
        assert_eq!(unrelated, missing);
        assert_eq!(unrelated.0, StatusCode::NOT_FOUND);

        // Уроки цели для назначения: у группы есть урок, у Ивана лично нет.
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons?kind=group&id={}", group.id),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lessons"].as_array().unwrap().len(), 1);
        let (_, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons?kind=student&id={}", ivan.id),
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(body["lessons"].as_array().unwrap().len(), 0);
        // Неизвестная цель — 404, а не пустой список.
        for (kind, text) in [("student", "Ученика нет в списке"), ("group", "Группы нет в списке")] {
            let (status, body) = testing::call(
                router,
                Method::GET,
                &format!("/api/lessons?kind={kind}&id=999999"),
                Some(TUTOR_ID),
                None,
            )
            .await;
            assert_eq!((status, body), (StatusCode::NOT_FOUND, json!({"error": text})), "{kind}");
        }
        let (status, _) = testing::call(
            router,
            Method::GET,
            "/api/lessons?kind=alien&id=1",
            Some(TUTOR_ID),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn target_lessons_foreign_target_is_404() {
        let app = testing::app("tests-target-foreign").await;
        let other = second_tutor(&app).await;
        let b = app.state.db.scoped(other);
        let boy = student(&b, 77, "Чужой").await;
        let group = b.upsert_group("Чужая").await.unwrap();
        let get = |kind: &str, id: i64| {
            let router = app.router.clone();
            let uri = format!("/api/lessons?kind={kind}&id={id}");
            async move {
                testing::call(&router, Method::GET, &uri, Some(TUTOR_ID), None).await
            }
        };

        // Свой неактивный ученик существует: его прежние уроки остаются в списке.
        let a = app.state.db.scoped(TUTOR_ID);
        let own = student(&a, 88, "Свой").await;
        let lesson = book_for(
            &app,
            TUTOR_ID,
            Who::Student(own.id),
            tomorrow(&app.state.config, 11),
        )
        .await;
        a.deactivate_student(own.user_id).await.unwrap();
        let (status, body) = get("student", own.id).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["lessons"][0]["id"], lesson);

        for (kind, id, text) in [
            ("student", boy.id, "Ученика нет в списке"),
            ("group", group.id, "Группы нет в списке"),
        ] {
            let foreign = get(kind, id).await;
            let missing = get(kind, 999_999).await;
            assert_eq!(
                foreign,
                (StatusCode::NOT_FOUND, json!({"error": text})),
                "{kind}"
            );
            assert_eq!(foreign, missing, "{kind}");
        }
    }

    #[tokio::test]
    async fn my_tests_use_viewer_zone() {
        let app = testing::app("tests-viewer-my").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let lesson = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let tid = create_test(&app).await;
        testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}, "lesson_id": lesson})),
        )
        .await;
        let info = state.db.assignments_for_student(ivan.id).await.unwrap().remove(0);

        // No stored zone: the list keeps the tutor-zone strings.
        let (status, body) =
            testing::call(router, Method::GET, "/api/my/tests", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tests"][0]["created_at"], iso(config.local(info.created_at)));
        assert_eq!(
            body["tests"][0]["lesson_start"],
            iso(config.local(info.lesson_start.unwrap()))
        );

        // A stored zone shifts both instants and leaves the rest untouched.
        state.db.set_user_timezone(42, "Asia/Vladivostok").await.unwrap();
        let tz = Asia::Vladivostok;
        let (status, body) =
            testing::call(router, Method::GET, "/api/my/tests", Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        let test = &body["tests"][0];
        assert_eq!(test["created_at"], iso(local(tz, info.created_at)));
        assert_eq!(test["lesson_start"], iso(local(tz, info.lesson_start.unwrap())));
        assert_ne!(test["created_at"], iso(config.local(info.created_at)));
        assert_ne!(test["lesson_start"], iso(config.local(info.lesson_start.unwrap())));
        assert_eq!(test["status"], "assigned");
        assert!(test["submitted_at"].is_null());
    }

    #[tokio::test]
    async fn assignment_and_submission_follow_viewer_zone() {
        let app = testing::app("tests-viewer-owner").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let lesson = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let tid = create_test(&app).await;
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}, "lesson_id": lesson})),
        )
        .await;
        let aid = body["assignment_ids"][0].as_i64().unwrap();
        let uri = format!("/api/assignments/{aid}");
        state.db.set_user_timezone(42, "Asia/Vladivostok").await.unwrap();
        state.db.set_user_timezone(55, "Asia/Yekaterinburg").await.unwrap();
        let vlad = Asia::Vladivostok;
        let yek = Asia::Yekaterinburg;

        // The submit response already carries the student's zone. 10:00Z is 20:00 there.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("{uri}/submit"),
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let submitted = state.db.latest_submission(aid).await.unwrap().unwrap();
        assert_eq!(body["submitted_at"], iso(local(vlad, submitted.submitted_at)));
        assert_ne!(body["submitted_at"], iso(config.local(submitted.submitted_at)));
        assert!(body["reviewed_at"].is_null());

        // The review response stays tutor-zone.
        let (status, body) = testing::call(
            router,
            Method::POST,
            &format!("{uri}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5", "comment": "Отлично"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let rev = state.db.latest_submission(aid).await.unwrap().unwrap();
        let reviewed_at = rev.reviewed_at.expect("review stores the instant");
        assert_eq!(body["status"], "reviewed");
        assert_eq!(body["reviewed_at"], iso(config.local(reviewed_at)));
        let info = state.db.assignments_for_student(ivan.id).await.unwrap().remove(0);
        let lesson_start = info.lesson_start.unwrap();
        let check = |body: &Value, tz: chrono_tz::Tz| {
            assert_eq!(
                body["assignment"]["created_at"],
                iso(local(tz, info.created_at))
            );
            assert_eq!(body["assignment"]["lesson_start"], iso(local(tz, lesson_start)));
            assert_eq!(
                body["assignment"]["submitted_at"],
                iso(local(tz, info.submitted_at.unwrap()))
            );
            assert_eq!(body["submission"]["submitted_at"], iso(local(tz, rev.submitted_at)));
            assert_eq!(body["submission"]["reviewed_at"], iso(local(tz, reviewed_at)));
        };

        // The owner and the parent each read the same assignment in their own zone.
        let (status, mine) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        check(&mine, vlad);
        let (status, parent_view) = testing::call(router, Method::GET, &uri, Some(55), None).await;
        assert_eq!(status, StatusCode::OK);
        check(&parent_view, yek);
        assert_ne!(
            parent_view["assignment"]["lesson_start"],
            mine["assignment"]["lesson_start"]
        );
        assert!(parent_view.get("answers").is_none());
        assert!(parent_view.get("typed_answers").is_none());

        // The tutor keeps the configured zone, the key, and no viewer answers.
        let (status, tutor) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        check(&tutor, config.behavior().timezone);
        assert_eq!(tutor["answers"], key());
        for path in [
            ("assignment", "created_at"),
            ("assignment", "lesson_start"),
            ("assignment", "submitted_at"),
            ("submission", "submitted_at"),
            ("submission", "reviewed_at"),
        ] {
            assert_ne!(mine[path.0][path.1], tutor[path.0][path.1], "{path:?}");
        }
    }

    #[tokio::test]
    async fn lesson_tests_start_follows_viewer_zone() {
        let app = testing::app("tests-viewer-lesson").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        state.db.set_user_timezone(42, "Asia/Vladivostok").await.unwrap();
        state.db.set_user_timezone(55, "Asia/Yekaterinburg").await.unwrap();
        let lesson = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let tid = create_test(&app).await;
        testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}, "lesson_id": lesson})),
        )
        .await;
        let at = state.db.lesson(lesson).await.unwrap().unwrap().starts_at;
        let uri = format!("/api/lessons/{lesson}/tests");

        // Student: 10:00Z is 20:00 in Vladivostok, in the header and the card.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(42), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["start"], iso(local(Asia::Vladivostok, at)));
        assert_eq!(body["tests"][0]["lesson_start"], iso(local(Asia::Vladivostok, at)));

        // Parent: 15:00 in Yekaterinburg.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(55), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["start"], iso(local(Asia::Yekaterinburg, at)));
        assert_eq!(body["tests"][0]["lesson_start"], iso(local(Asia::Yekaterinburg, at)));
        assert_ne!(body["start"], iso(local(Asia::Vladivostok, at)));

        // Tutor: the configured zone, as before.
        let (status, body) = testing::call(router, Method::GET, &uri, Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["start"], iso(config.local(at)));
        assert_eq!(body["tests"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn parent_read_access() {
        let app = testing::app("tests-parent").await;
        let (state, config) = (&app.state, &app.state.config);
        let router = &app.router;
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let l = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let lf = book(state, Who::Student(petr.id), tomorrow(config, 12)).await;

        // Тест с пояснениями; назначения Ивану и Петру с их уроками.
        let mut body = test_body();
        body["json"] = explained_survey();
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(TUTOR_ID), Some(body)).await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}, "lesson_id": l})),
        )
        .await;
        let aid = body["assignment_ids"][0].as_i64().unwrap();
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": petr.id}, "lesson_id": lf})),
        )
        .await;
        let bid = body["assignment_ids"][0].as_i64().unwrap();

        // Родителю назначение своего ребёнка: без ключа, пояснения скрыты до сдачи.
        let uri = format!("/api/assignments/{aid}");
        let (status, body) = testing::call(router, Method::GET, &uri, Some(55), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("answers").is_none());
        assert_eq!(body["json"], survey());
        assert!(body["submission"].is_null());
        assert_eq!(body["assignment"]["status"], "assigned");
        assert!(body["assignment"]["comment"].is_null());
        // Чужое назначение и несуществующее — одинаковый 404.
        assert_eq!(
            testing::call(
                router,
                Method::GET,
                &format!("/api/assignments/{bid}"),
                Some(55),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        assert_eq!(
            testing::call(router, Method::GET, "/api/assignments/9999", Some(55), None).await,
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        assert_eq!(
            testing::call(router, Method::GET, &uri, None, None).await,
            (StatusCode::UNAUTHORIZED, json!({"error": NO_AUTH}))
        );

        // Тесты урока: только назначения детей родителя; чужой урок — 404.
        let (status, body) =
            testing::call(router, Method::GET, &format!("/api/lessons/{l}/tests"), Some(55), None)
                .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tests"].as_array().unwrap().len(), 1);
        assert_eq!(body["tests"][0]["student_name"], "Иван");
        assert_eq!(
            testing::call(
                router,
                Method::GET,
                &format!("/api/lessons/{lf}/tests"),
                Some(55),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        assert_eq!(
            testing::call(
                router,
                Method::GET,
                &format!("/api/lessons/{}/tests", l + 1000),
                Some(55),
                None
            )
            .await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );

        // Файлы ответов загружаются до сдачи: родителю файлы своего ребёнка, чужие — 404.
        let (content_type, bytes) =
            multipart_body("q3_file", "ответ.pdf", "application/pdf", b"pdf-data");
        let (status, _, bytes) = testing::call_raw(
            router,
            Method::POST,
            &format!("{uri}/upload"),
            Some(42),
            Some(&content_type),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let upload: Value = serde_json::from_slice(&bytes).unwrap();
        let upload_id = upload["id"].as_i64().unwrap();
        let (status, _, bytes) = testing::call_raw(
            router,
            Method::GET,
            &format!("/api/uploads/{upload_id}"),
            Some(55),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"pdf-data");
        let (content_type, bytes) =
            multipart_body("q3_file", "ответ.pdf", "application/pdf", b"pdf-data");
        let (status, _, bytes) = testing::call_raw(
            router,
            Method::POST,
            &format!("/api/assignments/{bid}/upload"),
            Some(43),
            Some(&content_type),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let upload: Value = serde_json::from_slice(&bytes).unwrap();
        let uid2 = upload["id"].as_i64().unwrap();
        let (status, _, bytes) = testing::call_raw(
            router,
            Method::GET,
            &format!("/api/uploads/{uid2}"),
            Some(55),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error": "Файл не найден"})
        );

        // После сдачи пояснения открываются, ключ по-прежнему скрыт.
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("{uri}/submit"),
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, body) = testing::call(router, Method::GET, &uri, Some(55), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["json"], explained_survey());
        assert!(body.get("answers").is_none());
        assert_eq!(body["submission"]["status"], "submitted");

        // Проверка репетитора: комментарий виден родителю в назначении и сдаче.
        testing::call(
            router,
            Method::POST,
            &format!("{uri}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5", "comment": "Отлично"})),
        )
        .await;
        let (_, body) = testing::call(router, Method::GET, &uri, Some(55), None).await;
        assert_eq!(body["assignment"]["comment"], "Отлично");
        assert_eq!(body["assignment"]["status"], "reviewed");
        assert_eq!(body["assignment"]["grade"], "5");
        assert_eq!(body["submission"]["comment"], "Отлично");

        // Отказы на запись родителю сохранены.
        let student_only = (StatusCode::FORBIDDEN, json!({"error": STUDENT_ONLY}));
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                &format!("{uri}/submit"),
                Some(55),
                Some(json!({"answers": data()})),
            )
            .await,
            student_only
        );
        let (content_type, bytes) =
            multipart_body("q3_file", "ответ.pdf", "application/pdf", b"pdf-data");
        let (status, _, bytes) = testing::call_raw(
            router,
            Method::POST,
            &format!("{uri}/upload"),
            Some(55),
            Some(&content_type),
            bytes,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"error": STUDENT_ONLY})
        );
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                &format!("{uri}/review"),
                Some(55),
                Some(json!({"grade": "5"})),
            )
            .await,
            (StatusCode::FORBIDDEN, json!({"error": TUTOR_ONLY}))
        );
        assert_eq!(
            testing::call(router, Method::GET, "/api/my/tests", Some(55), None).await,
            student_only
        );

        // Привязка второго ребёнка открывает его назначения и файлы.
        state.db.link_child(olga.id, petr.id).await.unwrap();
        let (status, body) =
            testing::call(router, Method::GET, &format!("/api/assignments/{bid}"), Some(55), None)
                .await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.get("answers").is_none());
        let (status, body) = testing::call(
            router,
            Method::GET,
            &format!("/api/lessons/{lf}/tests"),
            Some(55),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["tests"].as_array().unwrap().len(), 1);
        assert_eq!(
            testing::call_raw(
                router,
                Method::GET,
                &format!("/api/uploads/{uid2}"),
                Some(55),
                None,
                Vec::new(),
            )
            .await
            .0,
            StatusCode::OK
        );

        // Отвязка и деактивация родителя закрывают доступ.
        state.db.unlink_child(olga.id, ivan.id).await.unwrap();
        assert_eq!(
            testing::call(router, Method::GET, &uri, Some(55), None).await,
            (StatusCode::NOT_FOUND, json!({"error": "Тест не найден"}))
        );
        assert_eq!(
            testing::call(router, Method::GET, &format!("/api/lessons/{l}/tests"), Some(55), None)
                .await,
            (StatusCode::NOT_FOUND, json!({"error": "Урок не найден"}))
        );
        state.db.deactivate_parent(55).await.unwrap();
        assert_eq!(
            testing::call(router, Method::GET, &uri, Some(55), None).await,
            (StatusCode::FORBIDDEN, json!({"error": STRANGER}))
        );
    }

    #[tokio::test]
    async fn submit_and_review_notify_parents() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let app =
            testing::app_with_api("tests-parent-notify", testing::send_stub(log.clone()).await)
                .await;
        let (state, router) = (&app.state, &app.router);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let web = state
            .db
            .create_web_parent("Павел", "+7 999 111-22-33")
            .await
            .unwrap()
            .unwrap();
        state.db.link_child(web.parent.id, ivan.id).await.unwrap();
        // «Чужой» родитель: ничего получить не должна.
        let nina = parent(&state.db, 57, "Нина").await;
        state.db.link_child(nina.id, petr.id).await.unwrap();

        let tid = create_test(&app).await;
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let aid = body["assignment_ids"][0].as_i64().unwrap();
        // Назначение шлёт сообщение ученику: журнал очищаем.
        log.lock().unwrap().clear();

        // Сдача: уведомление только родителю (репетитору и Нине не уходит).
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{aid}/submit"),
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            testing::sent(&log),
            vec![(55, "🧪 Иван сдал тест «Контрольная»".to_string())]
        );

        // Проверка с комментарием: сначала ученику (с кнопкой), затем родителю.
        log.lock().unwrap().clear();
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{aid}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "5", "comment": "Отлично"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            testing::sent(&log),
            vec![
                (42, "🧪 Тест «Контрольная» проверен: 5\nКомментарий: Отлично".to_string()),
                (55, "🧪 Иван — тест «Контрольная» проверен: 5\nКомментарий: Отлично".to_string()),
            ]
        );
        let entries = log.lock().unwrap().clone();
        let to_student = entries
            .iter()
            .find(|v| v["chat_id"].as_i64() == Some(42))
            .unwrap();
        assert!(to_student.get("reply_markup").is_some());
        let to_parent = entries
            .iter()
            .find(|v| v["chat_id"].as_i64() == Some(55))
            .unwrap();
        assert!(to_parent.get("reply_markup").is_none());

        // Без комментария: строки «Комментарий» нет ни у кого.
        let (_, body) = testing::call(
            router,
            Method::POST,
            &format!("/api/tests/{tid}/assign"),
            Some(TUTOR_ID),
            Some(json!({"who": {"kind": "student", "id": ivan.id}})),
        )
        .await;
        let bid = body["assignment_ids"][0].as_i64().unwrap();
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{bid}/submit"),
            Some(42),
            Some(json!({"answers": data()})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        log.lock().unwrap().clear();
        let (status, _) = testing::call(
            router,
            Method::POST,
            &format!("/api/assignments/{bid}/review"),
            Some(TUTOR_ID),
            Some(json!({"grade": "4"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            testing::sent(&log),
            vec![
                (42, "🧪 Тест «Контрольная» проверен: 4".to_string()),
                (55, "🧪 Иван — тест «Контрольная» проверен: 4".to_string()),
            ]
        );
    }

    /// Чужой id отвечает как несуществующий: тот же статус и то же тело.
    async fn foreign_is_absent(
        app: &testing::TestApp,
        method: Method,
        foreign: &str,
        absent: &str,
    ) {
        let foreign =
            testing::call(&app.router, method.clone(), foreign, Some(TUTOR_ID), None).await;
        let absent = testing::call(&app.router, method, absent, Some(TUTOR_ID), None).await;
        assert_eq!(foreign.0, StatusCode::NOT_FOUND, "{foreign:?}");
        assert_eq!(foreign, absent);
    }

    #[tokio::test]
    async fn two_tutors_test_library_is_404() {
        let app = testing::app("tests-two-tutors").await;
        let other = second_tutor(&app).await;
        let router = &app.router;

        // Библиотека B: тест создаёт сам B.
        let (status, body) =
            testing::call(router, Method::POST, "/api/tests", Some(other), Some(test_body()))
                .await;
        assert_eq!(status, StatusCode::CREATED);
        let id = body["id"].as_i64().unwrap();

        // Список A не содержит теста B.
        let (status, list) =
            testing::call(router, Method::GET, "/api/tests", Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            list.as_array().unwrap().iter().all(|test| test["id"] != id),
            "{list}"
        );

        // Чтение, удаление и результаты чужого теста — тот же 404, что у несуществующего.
        foreign_is_absent(&app, Method::GET, &format!("/api/tests/{id}"), "/api/tests/999999")
            .await;
        foreign_is_absent(&app, Method::DELETE, &format!("/api/tests/{id}"), "/api/tests/999999")
            .await;
        foreign_is_absent(
            &app,
            Method::GET,
            &format!("/api/tests/{id}/results"),
            "/api/tests/999999/results",
        )
        .await;

        // Свой тест B видит.
        let (status, body) =
            testing::call(router, Method::GET, &format!("/api/tests/{id}"), Some(other), None)
                .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["id"], id);
    }

    async fn make_folder(app: &testing::TestApp, name: &str) -> i64 {
        let (status, body) = testing::call(
            &app.router,
            Method::POST,
            "/api/test-folders",
            Some(TUTOR_ID),
            Some(json!({"name": name})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        body["id"].as_i64().unwrap()
    }

    #[tokio::test]
    async fn folders_validate_and_move() {
        let app = testing::app("tests-folders").await;
        let router = &app.router;
        let folder = make_folder(&app, "  Алгебра  ").await;

        let (status, body) =
            testing::call(router, Method::GET, "/api/test-folders", Some(TUTOR_ID), None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, json!([{"id": folder, "name": "Алгебра"}]));

        // Пустое и слишком длинное имя — 422; 80 кириллических букв считаются
        // по символам, а не по байтам.
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                "/api/test-folders",
                Some(TUTOR_ID),
                Some(json!({"name": "  "})),
            )
            .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "Укажите название папки"}),
            )
        );
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                "/api/test-folders",
                Some(TUTOR_ID),
                Some(json!({"name": "ф".repeat(81)})),
            )
            .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "Название папки — от 1 до 80 символов"}),
            )
        );
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                "/api/test-folders",
                Some(TUTOR_ID),
                Some(json!({"name": "ф".repeat(80)})),
            )
            .await
            .0,
            StatusCode::CREATED
        );
        // Повтор без учёта регистра — 422.
        assert_eq!(
            testing::call(
                router,
                Method::POST,
                "/api/test-folders",
                Some(TUTOR_ID),
                Some(json!({"name": "алгебра"})),
            )
            .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "Папка с таким названием уже есть"}),
            )
        );

        // Перенос в папку виден в списке тестов.
        let id = create_test(&app).await;
        let move_uri = format!("/api/tests/{id}/folder");
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &move_uri,
            Some(TUTOR_ID),
            Some(json!({"folder_id": folder})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, list) =
            testing::call(router, Method::GET, "/api/tests", Some(TUTOR_ID), None).await;
        assert_eq!(list[0]["folder_id"], folder);

        // Правка конструктором (PUT тела теста) не убирает тест из папки.
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &format!("/api/tests/{id}"),
            Some(TUTOR_ID),
            Some(test_body()),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, list) =
            testing::call(router, Method::GET, "/api/tests", Some(TUTOR_ID), None).await;
        assert_eq!(list[0]["folder_id"], folder);

        // Явный null убирает тест из папки; пропущенное поле — неверный запрос.
        let (status, _) = testing::call(
            router,
            Method::PUT,
            &move_uri,
            Some(TUTOR_ID),
            Some(json!({"folder_id": null})),
        )
        .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let (_, list) =
            testing::call(router, Method::GET, "/api/tests", Some(TUTOR_ID), None).await;
        assert_eq!(list[0]["folder_id"], Value::Null);
        assert_eq!(
            testing::call(router, Method::PUT, &move_uri, Some(TUTOR_ID), Some(json!({}))).await,
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "Неверный запрос"}),
            )
        );

        // Неизвестная папка и неизвестный тест — 404.
        assert_eq!(
            testing::call(
                router,
                Method::PUT,
                &move_uri,
                Some(TUTOR_ID),
                Some(json!({"folder_id": 999999})),
            )
            .await,
            (
                StatusCode::NOT_FOUND,
                json!({"error": "Папка не найдена"}),
            )
        );
        assert_eq!(
            testing::call(
                router,
                Method::PUT,
                "/api/tests/999999/folder",
                Some(TUTOR_ID),
                Some(json!({"folder_id": folder})),
            )
            .await,
            (
                StatusCode::NOT_FOUND,
                json!({"error": "Тест не найден"}),
            )
        );
    }

    #[tokio::test]
    async fn two_tutors_folders_are_404() {
        let app = testing::app("tests-folders-two-tutors").await;
        let other = second_tutor(&app).await;
        let router = &app.router;

        let id = create_test(&app).await;
        let mine = make_folder(&app, "Моя").await;
        // Одинаковое имя допустимо в другом кабинете.
        let (status, body) = testing::call(
            router,
            Method::POST,
            "/api/test-folders",
            Some(other),
            Some(json!({"name": "Моя"})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let foreign = body["id"].as_i64().unwrap();

        // Список A не содержит папку B.
        let (_, folders) =
            testing::call(router, Method::GET, "/api/test-folders", Some(TUTOR_ID), None).await;
        assert_eq!(folders, json!([{"id": mine, "name": "Моя"}]));

        // Свой тест нельзя положить в чужую папку; он остаётся без папки.
        assert_eq!(
            testing::call(
                router,
                Method::PUT,
                &format!("/api/tests/{id}/folder"),
                Some(TUTOR_ID),
                Some(json!({"folder_id": foreign})),
            )
            .await,
            (
                StatusCode::NOT_FOUND,
                json!({"error": "Папка не найдена"}),
            )
        );
        let (_, list) =
            testing::call(router, Method::GET, "/api/tests", Some(TUTOR_ID), None).await;
        assert_eq!(list[0]["folder_id"], Value::Null);

        // Чужой тест не виден и не переносится.
        let (status, body) = testing::call(
            router,
            Method::POST,
            "/api/tests",
            Some(other),
            Some(test_body()),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let foreign_test = body["id"].as_i64().unwrap();
        assert_eq!(
            testing::call(
                router,
                Method::PUT,
                &format!("/api/tests/{foreign_test}/folder"),
                Some(TUTOR_ID),
                Some(json!({"folder_id": mine})),
            )
            .await,
            (
                StatusCode::NOT_FOUND,
                json!({"error": "Тест не найден"}),
            )
        );
    }
}
