//! Файлы из браузера: материалы, задания и работы учеников — загрузка, текстовые
//! добавления, списки, очистка и отдача файлов (с диска потоком, из Telegram прокси).
use crate::{
    bot::role::Role,
    db::{AttachmentSource, Db, ReplacementFile},
    models::{Material, MaterialKind, Student, Work},
    service::{self, Refusal},
    storage,
    web::{
        AppState,
        auth::{self, Caller, StudentCaller, Tutor},
        error::ApiError,
        extract::{ApiJson, ApiPath},
    },
};
use axum::{
    Json,
    body::Body,
    extract::{Multipart, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use teloxide::{net::Download, prelude::*};
use tokio_util::io::ReaderStream;

/// Telegram-файл больше предела скачивания через Bot API.
pub const TOO_BIG_FOR_BROWSER: &str =
    "Файл больше 20 МБ. Отправителю нужно загрузить оригинал через сайт";

/// Текст или вложение урока. У доступного файла есть ссылка на скачивание.
#[derive(Serialize)]
pub struct FileItem {
    id: i64,
    kind: MaterialKind,
    text: Option<String>,
    filename: Option<String>,
    mime: Option<String>,
    size: Option<i64>,
    url: Option<String>,
    needs_web_upload: bool,
}

impl FileItem {
    pub fn new(source: &str, m: &Material) -> Self {
        let needs_web_upload = pending_web_upload(m);
        FileItem {
            id: m.id,
            kind: m.kind,
            text: m.text.clone(),
            filename: m.filename.clone(),
            mime: m.mime.clone(),
            size: m
                .size
                .filter(|size| *size != storage::TELEGRAM_OVERSIZE_UNKNOWN),
            url: (!needs_web_upload && (m.file_id.is_some() || m.path.is_some()))
                .then(|| format!("/api/files/{source}/{}", m.id)),
            needs_web_upload,
        }
    }
}

/// Работа ученика: файл, имя ученика и комментарий репетитора.
#[derive(Serialize)]
pub struct WorkItem {
    #[serde(flatten)]
    item: FileItem,
    student_name: String,
    /// Комментарий репетитора к работе; null, пока не оставлен.
    comment: Option<String>,
}

impl From<&Work> for WorkItem {
    fn from(w: &Work) -> Self {
        WorkItem {
            item: FileItem::new("works", &Material::from(w)),
            student_name: w.student_name.clone(),
            comment: w.comment.clone(),
        }
    }
}

/// Ответ на успешное добавление: id строки и адрес отдачи файла (у текста null).
#[derive(Serialize)]
pub struct Added {
    id: i64,
    url: Option<String>,
}

#[derive(Serialize)]
pub struct Materials {
    materials: Vec<FileItem>,
}

#[derive(Serialize)]
pub struct Homework {
    homework: Vec<FileItem>,
}

#[derive(Serialize)]
pub struct Works {
    works: Vec<WorkItem>,
}

#[derive(Deserialize)]
pub struct TextBody {
    text: String,
}

/// Разбирает multipart загрузки: поле `file` обязательно, `text` — необязательная
/// подпись. Пустая после обрезки подпись не сохраняется.
pub(super) async fn parse_upload(
    mut multipart: Multipart,
) -> Result<(String, String, axum::body::Bytes, Option<String>), ApiError> {
    let bad = || ApiError::BadRequest("Неверный запрос".into());
    let mut file = None;
    let mut caption = None;
    while let Some(field) = multipart.next_field().await.map_err(|_| bad())? {
        match field.name() {
            Some("file") => {
                let filename = field.file_name().unwrap_or("файл").to_string();
                let mime = field.content_type().unwrap_or("").to_string();
                let bytes = field.bytes().await.map_err(|_| bad())?;
                file = Some((filename, mime, bytes));
            }
            Some("text") => {
                caption = Some(field.text().await.map_err(|_| bad())?);
            }
            _ => {}
        }
    }
    let Some((filename, mime, bytes)) = file else {
        return Err(bad());
    };
    let caption = caption
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    Ok((filename, mime, bytes, caption))
}

/// Разбирает multipart загрузки вложения: поле `file` обязательно и пишется
/// на диск потоком, `text` — необязательная подпись; она может идти до файла
/// или после. Тип проверяется до записи на диск, пустая подпись не сохраняется.
async fn parse_lesson_upload(
    config: &crate::config::Config,
    mut multipart: Multipart,
) -> Result<(String, String, storage::Stored, Option<String>), ApiError> {
    let bad = || ApiError::BadRequest("Неверный запрос".into());
    let mut file = None;
    let mut caption = None;
    while let Some(mut field) = multipart.next_field().await.map_err(|_| bad())? {
        match field.name() {
            Some("file") => {
                if file.is_some() {
                    return Err(bad());
                }
                let filename = field.file_name().unwrap_or("файл").to_string();
                let mime = field.content_type().unwrap_or("").to_string();
                // Тип известен до тела: неподходящий файл не пишем на диск.
                if !storage::allowed_lesson_mime(&mime) {
                    return Err(Refusal::Invalid(storage::BAD_TYPE.into()).into());
                }
                let stored =
                    storage::save_stream(&config.uploads_dir, config.lesson_file_max(), field)
                        .await?
                        .map_err(|text| ApiError::from(Refusal::Invalid(text)))?;
                file = Some((filename, mime, stored));
            }
            Some("text") => {
                let mut bytes = Vec::new();
                while let Some(chunk) = field.chunk().await.map_err(|_| bad())? {
                    if bytes.len() + chunk.len() > 1024 * 1024 {
                        return Err(Refusal::Invalid("Подпись больше 1 МБ".into()).into());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                caption = Some(String::from_utf8(bytes).map_err(|_| bad())?);
            }
            _ => {}
        }
    }
    let Some((filename, mime, stored)) = file else {
        return Err(bad());
    };
    let caption = caption
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    Ok((filename, mime, stored, caption))
}

/// Загрузка файла материала: черновик материалов этого урока у репетитора.
pub async fn upload_material(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let (filename, mime, mut stored, caption) =
        parse_lesson_upload(&tutor.config, multipart).await?;
    let id = service::lessons::add_material_file(
        &tutor.config,
        &tutor.db,
        id,
        &filename,
        &mime,
        &mut stored,
        caption.as_deref(),
    )
    .await??;
    Ok((
        StatusCode::CREATED,
        Json(Added {
            id,
            url: Some(format!("/api/files/materials/{id}")),
        }),
    ))
}

/// Замена недоступного Telegram-файла с сохранением строки и подписи.
pub async fn replace_attachment(
    caller: Caller,
    ApiPath((source, id)): ApiPath<(String, i64)>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let source_kind = attachment_source(&source)?;
    let (owner_id, material) = find_attachment(&caller.db, source_kind, id).await?;
    let allowed = match (&caller.role, source_kind) {
        (Role::Tutor, AttachmentSource::Materials | AttachmentSource::Homework) => true,
        (Role::Student(student), AttachmentSource::Works) => student.id == owner_id,
        _ => false,
    };
    if !allowed {
        return Err(Refusal::NotFound("Файл не найден").into());
    }
    let file_id = material
        .file_id
        .as_deref()
        .filter(|_| pending_web_upload(&material));
    let Some(file_id) = file_id else {
        return Err(
            Refusal::Invalid("Заменить можно файл, ожидающий загрузки через сайт".into()).into(),
        );
    };
    let (filename, mime, mut stored, caption) =
        parse_lesson_upload(&caller.config, multipart).await?;
    let replacement = ReplacementFile {
        kind: service::kind_from_mime(&mime),
        filename: service::upload_filename(&filename),
        mime: &mime,
        size: stored.size as i64,
        path: &stored.name,
        text: caption.as_deref(),
    };
    if !caller
        .db
        .replace_attachment(source_kind, id, file_id, replacement)
        .await?
    {
        return Err(Refusal::NotFound("Файл не найден").into());
    }
    stored.keep();
    Ok((
        StatusCode::OK,
        Json(Added {
            id,
            url: Some(format!("/api/files/{source}/{id}")),
        }),
    ))
}

/// Загрузка файла задания: черновик задания этого урока у репетитора.
pub async fn upload_homework(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let (filename, mime, mut stored, caption) =
        parse_lesson_upload(&tutor.config, multipart).await?;
    let id = service::homework::add_homework_file(
        &tutor.config,
        &tutor.db,
        id,
        &filename,
        &mime,
        &mut stored,
        caption.as_deref(),
    )
    .await??;
    Ok((
        StatusCode::CREATED,
        Json(Added {
            id,
            url: Some(format!("/api/files/homework/{id}")),
        }),
    ))
}

/// Загрузка файла работы: черновик сдачи этого урока у ученика.
pub async fn upload_work(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let (filename, mime, mut stored, caption) =
        parse_lesson_upload(&caller.config, multipart).await?;
    let id = service::homework::add_work_file(
        &caller.config,
        &caller.db,
        &caller.student,
        id,
        &filename,
        &mime,
        &mut stored,
        caption.as_deref(),
    )
    .await??;
    Ok((
        StatusCode::CREATED,
        Json(Added {
            id,
            url: Some(format!("/api/files/works/{id}")),
        }),
    ))
}

/// Текстовый материал из браузера.
pub async fn text_material(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TextBody>,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Неверный запрос".into()));
    }
    let id = service::lessons::add_material_text(&tutor.config, &tutor.db, id, text).await??;
    Ok((StatusCode::CREATED, Json(Added { id, url: None })))
}

/// Текстовое задание из браузера.
pub async fn text_homework(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TextBody>,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Неверный запрос".into()));
    }
    let id = service::homework::add_homework_text(&tutor.config, &tutor.db, id, text).await??;
    Ok((StatusCode::CREATED, Json(Added { id, url: None })))
}

/// Текстовая работа из браузера.
pub async fn text_work(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TextBody>,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Неверный запрос".into()));
    }
    let id = service::homework::add_work_text(
        &caller.config,
        &caller.db,
        &caller.student,
        id,
        text,
    )
    .await??;
    Ok((StatusCode::CREATED, Json(Added { id, url: None })))
}

/// «Готово» репетитора: черновик материалов заканчивается, без уведомления.
pub async fn finish_materials(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::lessons::finish_materials(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Удаляет материалы урока вместе с файлами на диске.
pub async fn clear_materials(
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::lessons::clear_materials(&tutor.config, &tutor.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Удаляет работы ученика у урока вместе с файлами на диске.
pub async fn clear_works(
    caller: StudentCaller,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::homework::clear_student_works(&caller.config, &caller.db, &caller.student, id)
        .await??;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct WorkCommentBody {
    #[serde(default)]
    comment: Option<String>,
}

/// Комментарий репетитора к работе: обрезка, пустое или null стирает.
pub async fn set_work_comment(
    State(state): State<AppState>,
    tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<WorkCommentBody>,
) -> Result<StatusCode, ApiError> {
    service::homework::set_work_comment(
        &state.bot,
        &tutor.config,
        &tutor.db,
        id,
        body.comment.as_deref(),
    )
    .await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Чьи работы видны в списках урока: репетитору все, ученику свои,
/// родителю — всех его детей, получателей урока.
pub(super) enum ListView {
    Tutor,
    Student(Student),
    Parent(Vec<Student>),
}

/// Доступ к спискам урока: урок существует; ученику — только его урок,
/// родителю — урок хотя бы одного его ребёнка. Чужой урок выглядит как 404.
pub(super) async fn list_access(caller: &Caller, id: i64) -> Result<ListView, ApiError> {
    if caller.db.lesson(id).await?.is_none() {
        return Err(Refusal::NotFound("Урок не найден").into());
    }
    match &caller.role {
        Role::Tutor => Ok(ListView::Tutor),
        Role::Student(student) => {
            if !caller.db.lesson_recipients(id).await?.contains(&student.user_id) {
                return Err(Refusal::NotFound("Урок не найден").into());
            }
            Ok(ListView::Student(student.clone()))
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
            Ok(ListView::Parent(children))
        }
        Role::Stranger => Err(ApiError::Forbidden(auth::STRANGER)),
    }
}

/// Материалы урока: репетитору и ученикам урока.
pub async fn list_materials(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Materials>, ApiError> {
    list_access(&caller, id).await?;
    let materials = caller.db.materials(id).await?;
    Ok(Json(Materials {
        materials: materials
            .iter()
            .map(|m| FileItem::new("materials", m))
            .collect(),
    }))
}

/// Задание урока: репетитору и ученикам урока.
pub async fn list_homework(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Homework>, ApiError> {
    list_access(&caller, id).await?;
    let homework = caller.db.homework(id).await?;
    Ok(Json(Homework {
        homework: homework.iter().map(|m| FileItem::new("homework", m)).collect(),
    }))
}

/// Работы урока: репетитору все с именами и комментариями, ученику только свои,
/// родителю — работы всех его детей в этом уроке.
pub async fn list_works(
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Works>, ApiError> {
    let works = match list_access(&caller, id).await? {
        ListView::Tutor => caller.db.works(id).await?,
        ListView::Student(student) => caller.db.student_work_details(id, student.id).await?,
        ListView::Parent(children) => {
            let mut works = Vec::new();
            for child in &children {
                works.extend(caller.db.student_work_details(id, child.id).await?);
            }
            works
        }
    };
    Ok(Json(Works { works: works.iter().map(WorkItem::from).collect() }))
}

pub(super) fn pending_web_upload(material: &Material) -> bool {
    material.file_id.is_some()
        && material.path.is_none()
        && material
            .size
            .is_some_and(storage::exceeds_telegram_download_limit)
}

fn attachment_source(source: &str) -> Result<AttachmentSource, ApiError> {
    AttachmentSource::from_route(source)
        .ok_or_else(|| ApiError::BadRequest("Неверный запрос".into()))
}

async fn find_attachment(
    db: &Db,
    source: AttachmentSource,
    id: i64,
) -> Result<(i64, Material), ApiError> {
    let row = match source {
        AttachmentSource::Materials => db.material_file(id).await?,
        AttachmentSource::Homework => db.homework_file(id).await?,
        AttachmentSource::Works => db.work_file(id).await?,
    };
    row.ok_or_else(|| Refusal::NotFound("Файл не найден").into())
}

/// Отдача файла: с диска потоком, из Telegram — прокси через get_file.
/// Репетитору можно всё; ученику — материалы и ДЗ его уроков и только свои работы;
/// родителю — материалы и ДЗ уроков детей и работы всех детей.
pub async fn download(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath((source, id)): ApiPath<(String, i64)>,
) -> Result<Response, ApiError> {
    let source_kind = attachment_source(&source)?;
    let (owner_id, material) = find_attachment(&caller.db, source_kind, id).await?;
    let allowed = match &caller.role {
        Role::Tutor => true,
        Role::Student(student) => match source.as_str() {
            "works" => owner_id == student.id,
            _ => caller.db.lesson_recipients(owner_id).await?.contains(&student.user_id),
        },
        Role::Parent(parent) => {
            let children = caller.db.children_of_parent(parent.id).await?;
            match source.as_str() {
                // У работы owner_id — id ученика, у материала/ДЗ — id урока.
                "works" => children.iter().any(|c| c.id == owner_id),
                _ => {
                    let recipients = caller.db.lesson_recipients(owner_id).await?;
                    children.iter().any(|c| recipients.contains(&c.user_id))
                }
            }
        }
        Role::Stranger => false, // Caller не пропускает посторонних
    };
    if !allowed {
        return Err(Refusal::NotFound("Файл не найден").into());
    }
    if let Some(name) = &material.path {
        // Файл на диске: поток с заголовками из базы, как у файлов ответов тестов.
        let path = storage::path(&caller.config.uploads_dir, name);
        let file = tokio::fs::File::open(&path)
            .await
            .map_err(|_| Refusal::NotFound("Файл не найден"))?;
        let stream = ReaderStream::new(file);
        let mut response = Body::from_stream(stream).into_response();
        let headers = response.headers_mut();
        headers.insert(
            header::CONTENT_TYPE,
            material
                .mime
                .as_deref()
                .unwrap_or("application/octet-stream")
                .parse()
                .unwrap_or(header::HeaderValue::from_static("application/octet-stream")),
        );
        headers.insert(
            header::CONTENT_DISPOSITION,
            storage::content_disposition(material.filename.as_deref().unwrap_or("файл"))
                .parse()
                .unwrap_or(header::HeaderValue::from_static("attachment")),
        );
        headers.insert(header::CONTENT_LENGTH, material.size.unwrap_or(0).into());
        return Ok(response);
    }
    let Some(file_id) = &material.file_id else {
        // Текстовая строка: файла нет.
        return Err(Refusal::NotFound("Файл не найден").into());
    };
    if pending_web_upload(&material) {
        return Err(Refusal::Invalid(TOO_BIG_FOR_BROWSER.into()).into());
    }
    let file = match state
        .bot
        .get_file(teloxide::types::FileId(file_id.clone()))
        .await
    {
        Ok(file) => file,
        Err(err) if storage::telegram_file_too_big(&err) => {
            caller
                .db
                .mark_oversized_attachment(
                    source_kind,
                    id,
                    file_id,
                    storage::TELEGRAM_OVERSIZE_UNKNOWN,
                )
                .await?;
            return Err(Refusal::Invalid(TOO_BIG_FOR_BROWSER.into()).into());
        }
        Err(_) => {
            return Err(ApiError::Internal(anyhow::anyhow!(
                "Telegram не вернул файл {id}"
            )));
        }
    };
    if file.size != u32::MAX && storage::exceeds_telegram_download_limit(i64::from(file.size)) {
        caller
            .db
            .mark_oversized_attachment(source_kind, id, file_id, i64::from(file.size))
            .await?;
        return Err(Refusal::Invalid(TOO_BIG_FOR_BROWSER.into()).into());
    }
    let mut response =
        Body::from_stream(state.bot.download_file_stream(&file.path)).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        storage::content_disposition(material.filename.as_deref().unwrap_or("файл"))
            .parse()
            .unwrap_or(header::HeaderValue::from_static("attachment")),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::TOO_BIG_FOR_BROWSER;
    use crate::{
        db::{Booking, UtcInterval},
        models::{DraftKind, MaterialKind, Who},
        service::now_utc,
        storage,
        web::{
            auth::{NO_AUTH, STRANGER, STUDENT_ONLY, TUTOR_ONLY},
            testing::{
                self, TUTOR_ID, book, book_for, parent, second_tutor, student, tomorrow,
                upload_body,
            },
        },
    };
    use axum::http::{header, Method, StatusCode};
    use chrono::TimeDelta;
    use futures_lite::AsyncReadExt as _;
    use serde_json::{Value, json};
    use tokio::io::AsyncReadExt as _;

    const BAD: &str = "Неверный запрос";
    const NO_DRAFT: &str = "Черновик не начат или устарел";

    fn err(text: &str) -> Value {
        json!({"error": text})
    }

    async fn post(app: &testing::TestApp, uri: &str, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::POST, uri, user, None).await
    }

    async fn post_json(
        app: &testing::TestApp,
        uri: &str,
        user: Option<i64>,
        body: Value,
    ) -> (StatusCode, Value) {
        testing::call(&app.router, Method::POST, uri, user, Some(body)).await
    }

    async fn get(app: &testing::TestApp, uri: &str, user: Option<i64>) -> (StatusCode, Value) {
        testing::call(&app.router, Method::GET, uri, user, None).await
    }

    async fn upload(
        app: &testing::TestApp,
        uri: &str,
        user: Option<i64>,
        body: (String, Vec<u8>),
    ) -> (StatusCode, Value) {
        let (content_type, bytes) = body;
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            uri,
            user,
            Some(&content_type),
            bytes,
        )
        .await;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    }

    fn png() -> (String, Vec<u8>) {
        upload_body("кот.png", "image/png", b"png-data", None)
    }

    #[tokio::test]
    async fn materials_upload_flow() {
        let app = testing::app("files-materials-flow").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;

        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/materials/start"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let (status, body) = upload(
            &app,
            &format!("/api/lessons/{id}/materials/upload"),
            Some(TUTOR_ID),
            upload_body("кот.png", "image/png", b"png-data", Some("подпись")),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let mid = body["id"].as_i64().unwrap();
        assert_eq!(
            body,
            json!({"id": mid, "url": format!("/api/files/materials/{mid}")})
        );
        // Черновик продлён после добавления.
        assert_eq!(
            state
                .db
                .draft(TUTOR_ID, chrono::Utc::now() + TimeDelta::minutes(10))
                .await
                .unwrap(),
            Some((id, DraftKind::Materials))
        );

        let (status, body) =
            get(&app, &format!("/api/lessons/{id}/materials"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"materials": [{
                "id": mid,
                "kind": "photo",
                "text": "подпись",
                "filename": "кот.png",
                "mime": "image/png",
                "size": 8,
                "url": format!("/api/files/materials/{mid}"),
                "needs_web_upload": false,
            }]})
        );

        let (status, headers, bytes) = testing::call_raw(
            &app.router,
            Method::GET,
            &format!("/api/files/materials/{mid}"),
            Some(TUTOR_ID),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"png-data");
        assert_eq!(headers["content-type"], "image/png");
        assert!(
            headers["content-disposition"]
                .to_str()
                .unwrap()
                .contains("filename*=UTF-8''")
        );
        assert_eq!(headers["content-length"], "8");

        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/materials/finish"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.draft(TUTOR_ID, chrono::Utc::now()).await.unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn upload_draft_refusals() {
        let app = testing::app("files-draft-refusals").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let other = book(state, Who::Student(ivan.id), tomorrow(config, 12)).await;
        let materials_upload = format!("/api/lessons/{id}/materials/upload");

        // Без черновика.
        assert_eq!(
            upload(&app, &materials_upload, Some(TUTOR_ID), png()).await,
            (StatusCode::CONFLICT, err(NO_DRAFT))
        );
        // Черновик задания — не черновик материалов.
        post(&app, &format!("/api/lessons/{id}/homework/start"), Some(TUTOR_ID)).await;
        assert_eq!(
            upload(&app, &materials_upload, Some(TUTOR_ID), png()).await,
            (StatusCode::CONFLICT, err(NO_DRAFT))
        );
        // Черновик урока A, загрузка в урок B.
        post(&app, &format!("/api/lessons/{id}/materials/start"), Some(TUTOR_ID)).await;
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{other}/materials/upload"),
                Some(TUTOR_ID),
                png()
            )
            .await,
            (StatusCode::CONFLICT, err(NO_DRAFT))
        );
        // Черновик репетитора — не черновик ученика.
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{id}/homework/works/upload"),
                Some(42),
                png()
            )
            .await,
            (StatusCode::CONFLICT, err(NO_DRAFT))
        );
        // Просроченный черновик.
        state
            .db
            .start_draft(
                TUTOR_ID,
                id,
                DraftKind::Materials,
                chrono::Utc::now() - TimeDelta::minutes(1),
            )
            .await
            .unwrap();
        assert_eq!(
            upload(&app, &materials_upload, Some(TUTOR_ID), png()).await,
            (StatusCode::CONFLICT, err(NO_DRAFT))
        );
        // Неизвестный урок.
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{}/materials/upload", id + 1000),
                Some(TUTOR_ID),
                png()
            )
            .await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        // Отменённый урок: черновик начат до отмены.
        let gone = book(state, Who::Student(ivan.id), tomorrow(config, 14)).await;
        post(&app, &format!("/api/lessons/{gone}/materials/start"), Some(TUTOR_ID)).await;
        state.db.cancel_lesson(gone).await.unwrap();
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{gone}/materials/upload"),
                Some(TUTOR_ID),
                png()
            )
            .await,
            (StatusCode::CONFLICT, err("Урок отменён"))
        );
        // Прошедший урок: материалы нельзя, задание можно.
        let now = chrono::Utc::now();
        let past = UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Student(ivan.id), &[past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let late = lessons[0].id;
        state
            .db
            .start_draft(TUTOR_ID, late, DraftKind::Materials, now + TimeDelta::minutes(30))
            .await
            .unwrap();
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{late}/materials/upload"),
                Some(TUTOR_ID),
                png()
            )
            .await,
            (StatusCode::CONFLICT, err("Урок уже прошёл"))
        );
        state
            .db
            .start_draft(TUTOR_ID, late, DraftKind::Homework, now + TimeDelta::minutes(30))
            .await
            .unwrap();
        let (status, _) = upload(
            &app,
            &format!("/api/lessons/{late}/homework/upload"),
            Some(TUTOR_ID),
            png(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
    }

    #[tokio::test]
    async fn upload_type_and_size() {
        // Предел 1 МБ: отказ проверяется маленьким телом, без 50 МиБ.
        let app = testing::app_with_limit("files-type-size", 1).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        post(&app, &format!("/api/lessons/{id}/materials/start"), Some(TUTOR_ID)).await;
        let uri = format!("/api/lessons/{id}/materials/upload");

        assert_eq!(
            upload(
                &app,
                &uri,
                Some(TUTOR_ID),
                upload_body("virus.exe", "application/x-msdownload", b"x", None)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::BAD_TYPE))
        );
        // Неподходящий тип и слишком большой файл не оставляют файлов на диске.
        assert!(!state.config.uploads_dir.exists());
        let big = vec![0u8; 1024 * 1024 + 1];
        assert_eq!(
            upload(
                &app,
                &uri,
                Some(TUTOR_ID),
                upload_body("big.png", "image/png", &big, None)
            )
            .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err(&storage::too_big(1024 * 1024))
            )
        );
        assert!(
            std::fs::read_dir(&state.config.uploads_dir)
                .unwrap()
                .next()
                .is_none()
        );
        // Multipart без файла: только подпись.
        let boundary = "----bot-test-boundary";
        let body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"text\"\r\n\r\nподпись\r\n--{boundary}--\r\n"
        );
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::POST,
            &uri,
            Some(TUTOR_ID),
            Some(&format!("multipart/form-data; boundary={boundary}")),
            body.into_bytes(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), err(BAD));

        // Роли и подпись.
        assert_eq!(
            upload(&app, &uri, Some(42), png()).await,
            (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
        );
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{id}/homework/works/upload"),
                Some(TUTOR_ID),
                png()
            )
            .await,
            (StatusCode::FORBIDDEN, err(STUDENT_ONLY))
        );
        assert_eq!(
            upload(&app, &uri, None, png()).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
        assert_eq!(
            upload(&app, "/api/lessons/abc/materials/upload", Some(TUTOR_ID), png()).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        let _ = std::fs::remove_dir_all(&state.config.uploads_dir);
    }

    #[tokio::test]
    async fn replace_telegram_material_flow() {
        let app = testing::app_with_limit("files-replace", 1).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let now = now_utc(config);
        // Telegram-строка с известным большим размером: браузер её не отдаст.
        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("tg-file"),
                Some(30 * 1024 * 1024),
                Some("старая подпись"),
                now,
            )
            .await
            .unwrap();
        let mid = state.db.materials(id).await.unwrap().last().unwrap().id;

        let (status, body) = get(
            &app,
            &format!("/api/lessons/{id}/materials"),
            Some(TUTOR_ID),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["materials"][0]["needs_web_upload"], true);
        assert_eq!(body["materials"][0]["size"], 30 * 1024 * 1024);

        let (status, body) = upload(
            &app,
            &format!("/api/files/materials/{mid}/replace"),
            Some(TUTOR_ID),
            upload_body(
                "новый.pdf",
                "application/pdf",
                b"pdf-data",
                Some("новая подпись"),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"id": mid, "url": format!("/api/files/materials/{mid}")})
        );

        let (owner, row) = state.db.material_file(mid).await.unwrap().unwrap();
        assert_eq!(owner, id);
        assert_eq!(row.id, mid);
        assert_eq!(row.kind, MaterialKind::Document);
        assert_eq!(row.file_id, None);
        assert!(row.path.is_some());
        assert_eq!(row.filename.as_deref(), Some("новый.pdf"));
        assert_eq!(row.mime.as_deref(), Some("application/pdf"));
        assert_eq!(row.size, Some(8));
        assert_eq!(row.text.as_deref(), Some("новая подпись"));

        // Список: id прежний, флаг погас.
        let (_, body) = get(
            &app,
            &format!("/api/lessons/{id}/materials"),
            Some(TUTOR_ID),
        )
        .await;
        assert_eq!(body["materials"][0]["id"], mid);
        assert_eq!(body["materials"][0]["needs_web_upload"], false);
        assert_eq!(
            body["materials"][0]["url"],
            json!(format!("/api/files/materials/{mid}"))
        );

        // Скачивание отдаёт новые байты с новым типом.
        let (status, headers, bytes) = testing::call_raw(
            &app.router,
            Method::GET,
            &format!("/api/files/materials/{mid}"),
            Some(42),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"pdf-data");
        assert_eq!(headers["content-type"], "application/pdf");
        assert_eq!(headers["content-length"], "8");

        // Без поля `text` прежняя подпись остаётся.
        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("tg-2"),
                Some(30 * 1024 * 1024),
                Some("прежняя"),
                now,
            )
            .await
            .unwrap();
        let second = state.db.materials(id).await.unwrap().last().unwrap().id;
        let (status, _) = upload(
            &app,
            &format!("/api/files/materials/{second}/replace"),
            Some(TUTOR_ID),
            upload_body("b.pdf", "application/pdf", b"x", None),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, row) = state.db.material_file(second).await.unwrap().unwrap();
        assert_eq!(row.text.as_deref(), Some("прежняя"));
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
    }

    #[tokio::test]
    async fn needs_web_upload_flag() {
        let app = testing::app_with_limit("files-needs-replace", 1).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let now = now_utc(config);
        // Маленький Telegram-файл: браузер отдаст.
        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("small"),
                Some(100),
                None,
                now,
            )
            .await
            .unwrap();
        // Старая Telegram-строка без размера: считаем, что может не отдаться.
        state
            .db
            .add_material(id, MaterialKind::Document, Some("old"), None, None, now)
            .await
            .unwrap();
        // Текст и файл с диска менять не нужно.
        state
            .db
            .add_material(id, MaterialKind::Text, None, None, Some("текст"), now)
            .await
            .unwrap();
        let disk = storage::save(&config.uploads_dir, b"disk").await.unwrap();
        state
            .db
            .add_material_file(
                id,
                MaterialKind::Document,
                "d.pdf",
                "application/pdf",
                disk.size as i64,
                &disk.name,
                None,
                now,
            )
            .await
            .unwrap();

        let (status, body) = get(
            &app,
            &format!("/api/lessons/{id}/materials"),
            Some(TUTOR_ID),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let flags: Vec<bool> = body["materials"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["needs_web_upload"].as_bool().unwrap())
            .collect();
        assert_eq!(flags, vec![false, false, false, false]);
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
    }

    #[tokio::test]
    async fn replace_material_refusals() {
        let app = testing::app_with_limit("files-replace-refusals", 1).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let now = now_utc(config);
        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("tg-a"),
                Some(30 * 1024 * 1024),
                None,
                now,
            )
            .await
            .unwrap();
        let mid = state.db.materials(id).await.unwrap().last().unwrap().id;
        let replace = |mid: i64| format!("/api/files/materials/{mid}/replace");
        let files = || {
            std::fs::read_dir(&config.uploads_dir)
                .map(|d| d.count())
                .unwrap_or(0)
        };
        assert_eq!(
            upload(&app, &replace(mid + 1000), Some(TUTOR_ID), png()).await,
            (StatusCode::NOT_FOUND, err("Файл не найден"))
        );
        // Текстовая строка не заменяется.
        state
            .db
            .add_material(id, MaterialKind::Text, None, None, Some("текст"), now)
            .await
            .unwrap();
        let text = state.db.materials(id).await.unwrap().last().unwrap().id;
        assert_eq!(
            upload(&app, &replace(text), Some(TUTOR_ID), png()).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Заменить можно файл, ожидающий загрузки через сайт")
            )
        );
        // Отказы не оставляют файлов на диске.
        assert_eq!(files(), 0);

        // Превышение предела: строка не меняется, файла-сироты нет.
        let before = state.db.material_file(mid).await.unwrap().unwrap().1;
        let big = vec![0u8; 1024 * 1024 + 1];
        assert_eq!(
            upload(
                &app,
                &replace(mid),
                Some(TUTOR_ID),
                upload_body("big.png", "image/png", &big, None)
            )
            .await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err(&storage::too_big(1024 * 1024))
            )
        );
        assert_eq!(
            state.db.material_file(mid).await.unwrap().unwrap().1,
            before
        );
        assert_eq!(files(), 0);

        // Строка с диска уже не Telegram-файл.
        post(
            &app,
            &format!("/api/lessons/{id}/materials/start"),
            Some(TUTOR_ID),
        )
        .await;
        let (status, body) = upload(
            &app,
            &format!("/api/lessons/{id}/materials/upload"),
            Some(TUTOR_ID),
            png(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let disk = body["id"].as_i64().unwrap();
        assert_eq!(
            upload(&app, &replace(disk), Some(TUTOR_ID), png()).await,
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                err("Заменить можно файл, ожидающий загрузки через сайт")
            )
        );
        assert_eq!(files(), 1);

        // Роли.
        parent(&state.db, 55, "Ольга").await;
        for (user, status, text) in [
            (Some(42), StatusCode::NOT_FOUND, "Файл не найден"),
            (Some(55), StatusCode::NOT_FOUND, "Файл не найден"),
            (None, StatusCode::UNAUTHORIZED, NO_AUTH),
        ] {
            assert_eq!(
                upload(&app, &replace(mid), user, png()).await,
                (status, err(text))
            );
        }
        let _ = std::fs::remove_dir_all(&config.uploads_dir);
    }

    #[tokio::test]
    async fn homework_and_works_flow() {
        let app = testing::app("files-homework-works").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;

        post(&app, &format!("/api/lessons/{id}/homework/start"), Some(TUTOR_ID)).await;
        let (status, body) = upload(
            &app,
            &format!("/api/lessons/{id}/homework/upload"),
            Some(TUTOR_ID),
            upload_body("задание.pdf", "application/pdf", b"pdf-data", None),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let hid = body["id"].as_i64().unwrap();
        assert_eq!(body["url"], json!(format!("/api/files/homework/{hid}")));
        let (status, body) = post_json(
            &app,
            &format!("/api/lessons/{id}/homework/text"),
            Some(TUTOR_ID),
            json!({"text": "Читать гл. 1"}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert!(body["id"].as_i64().is_some());
        assert_eq!(body["url"], Value::Null);
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/finish"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(
            state.db.draft(TUTOR_ID, chrono::Utc::now()).await.unwrap(),
            None
        );

        // Ученик сдаёт работы: файл и текст, затем «Готово» со старым контрактом.
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/submit"), Some(42)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let (status, body) = upload(
            &app,
            &format!("/api/lessons/{id}/homework/works/upload"),
            Some(42),
            png(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let wid = body["id"].as_i64().unwrap();
        assert_eq!(body["url"], json!(format!("/api/files/works/{wid}")));
        let (status, body) = post_json(
            &app,
            &format!("/api/lessons/{id}/homework/works/text"),
            Some(42),
            json!({"text": "Решение"}),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        assert_eq!(body["url"], Value::Null);
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/finish"), Some(42)).await,
            (
                StatusCode::OK,
                json!({"message": "Работы отправлены репетитору"})
            )
        );
        // «Готово» репетитора с работами: уведомление недостижимо, но запрос успешен.
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/finish"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
    }

    #[tokio::test]
    async fn student_replaces_large_telegram_work_in_browser() {
        use crate::db::{AttachmentTarget, IncomingAttachment};

        let app = testing::app_with_limit("files-large-browser-work", 25).await;
        let state = &app.state;
        let ivan = student(&state.db, 42, "Иван").await;
        student(&state.db, 43, "Пётр").await;
        let lesson = book(state, Who::Student(ivan.id), tomorrow(&state.config, 10)).await;
        let contents = vec![b'x'; 21 * 1024 * 1024];
        state
            .db
            .add_incoming_attachment(
                AttachmentTarget::Work(ivan.id),
                lesson,
                IncomingAttachment {
                    kind: MaterialKind::Video,
                    file_id: Some("too-big"),
                    text: Some("решение"),
                    filename: Some("решение.mp4"),
                    size: Some(contents.len() as i64),
                },
                now_utc(&state.config),
            )
            .await
            .unwrap();
        let id = state.db.student_works(lesson, ivan.id).await.unwrap()[0].id;
        let url = format!("/api/files/works/{id}");
        let replace = format!("{url}/replace");
        assert_eq!(
            upload(&app, &replace, Some(43), png()).await,
            (StatusCode::NOT_FOUND, err("Файл не найден")),
        );
        assert_eq!(
            upload(&app, &replace, Some(TUTOR_ID), png()).await,
            (StatusCode::NOT_FOUND, err("Файл не найден")),
        );
        assert_eq!(
            upload(
                &app,
                &replace,
                Some(42),
                upload_body("решение.mp4", "video/mp4", &contents, None)
            )
            .await,
            (StatusCode::OK, json!({ "id": id, "url": url })),
        );
        let (status, headers, body) = testing::call_raw(
            &app.router,
            Method::GET,
            &url,
            Some(TUTOR_ID),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "video/mp4");
        assert!(body == contents);
        let (_, work) = state.db.work_file(id).await.unwrap().unwrap();
        assert_eq!(work.text.as_deref(), Some("решение"));
        let _ = std::fs::remove_dir_all(&state.config.uploads_dir);
    }

    #[tokio::test]
    async fn text_adds() {
        let app = testing::app("files-text-adds").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        post(&app, &format!("/api/lessons/{id}/materials/start"), Some(TUTOR_ID)).await;
        let uri = format!("/api/lessons/{id}/materials/text");

        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"text": "   "})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        let (status, body) =
            post_json(&app, &uri, Some(TUTOR_ID), json!({"text": "  Текст  "})).await;
        assert_eq!(status, StatusCode::CREATED);
        let tid = body["id"].as_i64().unwrap();
        assert_eq!(body, json!({"id": tid, "url": null}));

        let (status, body) =
            get(&app, &format!("/api/lessons/{id}/materials"), Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            body,
            json!({"materials": [{
                "id": tid,
                "kind": "text",
                "text": "Текст",
                "filename": null,
                "mime": null,
                "size": null,
                "url": null,
                "needs_web_upload": false,
            }]})
        );
    }

    #[tokio::test]
    async fn list_permissions() {
        let app = testing::app("files-list-permissions").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let id = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let foreign = book(state, Who::Student(petr.id), tomorrow(config, 14)).await;
        let now = now_utc(config);
        state
            .db
            .add_material(
                id,
                MaterialKind::Text,
                None,
                None,
                Some("Читать гл. 1"),
                now,
            )
            .await
            .unwrap();
        state
            .db
            .add_homework(id, MaterialKind::Text, None, Some("Задача 1"), now)
            .await
            .unwrap();
        for (pupil, text) in [(&ivan, "Решение Ивана"), (&petr, "Решение Петра")] {
            state
                .db
                .add_work(id, pupil.id, MaterialKind::Text, None, Some(text), now)
                .await
                .unwrap();
        }

        for uri in [
            format!("/api/lessons/{id}/materials"),
            format!("/api/lessons/{id}/homework"),
        ] {
            assert_eq!(get(&app, &uri, Some(TUTOR_ID)).await.0, StatusCode::OK);
            assert_eq!(get(&app, &uri, Some(42)).await.0, StatusCode::OK);
        }
        // Чужой и неизвестный урок для ученика — как несуществующий.
        assert_eq!(
            get(&app, &format!("/api/lessons/{foreign}/materials"), Some(42)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            get(&app, &format!("/api/lessons/{}/materials", id + 1000), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );

        // Работы: репетитору все с именами, ученику только свои.
        let works = format!("/api/lessons/{id}/homework/works");
        let (status, body) = get(&app, &works, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["works"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["student_name"], "Иван");
        assert_eq!(items[0]["text"], "Решение Ивана");
        assert_eq!(items[1]["student_name"], "Пётр");
        assert_eq!(items[1]["text"], "Решение Петра");
        let (status, body) = get(&app, &works, Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["works"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["student_name"], "Иван");
        assert_eq!(items[0]["text"], "Решение Ивана");

        assert_eq!(
            get(&app, &format!("/api/lessons/{id}/materials"), Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(&app, &format!("/api/lessons/{id}/materials"), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
    }

    #[tokio::test]
    async fn parent_lists_and_works() {
        let app = testing::app("files-parent").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let g = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let p = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let f = book(state, Who::Student(petr.id), tomorrow(config, 14)).await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let now = now_utc(config);
        for id in [g, p] {
            state
                .db
                .add_material(
                    id,
                    MaterialKind::Text,
                    None,
                    None,
                    Some("Читать гл. 1"),
                    now,
                )
                .await
                .unwrap();
            state
                .db
                .add_homework(id, MaterialKind::Text, None, Some("Задача 1"), now)
                .await
                .unwrap();
        }
        for (id, pupil, text) in [
            (g, ivan.id, "Решение Ивана"),
            (g, petr.id, "Решение Петра"),
            (p, ivan.id, "Решение"),
        ] {
            state
                .db
                .add_work(id, pupil, MaterialKind::Text, None, Some(text), now)
                .await
                .unwrap();
        }
        let iwid = state
            .db
            .works(g)
            .await
            .unwrap()
            .iter()
            .find(|w| w.student_name == "Иван")
            .unwrap()
            .id;
        state.db.set_work_comment(iwid, Some("Молодец")).await.unwrap();

        // Списки уроков детей открыты, чужой и несуществующий — как 404.
        for uri in [
            format!("/api/lessons/{g}/materials"),
            format!("/api/lessons/{g}/homework"),
            format!("/api/lessons/{p}/materials"),
        ] {
            let (status, body) = get(&app, &uri, Some(55)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            let key = if uri.ends_with("/materials") { "materials" } else { "homework" };
            assert!(!body[key].as_array().unwrap().is_empty());
        }
        assert_eq!(
            get(&app, &format!("/api/lessons/{f}/materials"), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            get(&app, &format!("/api/lessons/{}/materials", g + 1000), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );

        // Работы: родителю только работы его детей, с комментариями.
        let works_uri = format!("/api/lessons/{g}/homework/works");
        let (status, body) = get(&app, &works_uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["works"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["student_name"], "Иван");
        assert_eq!(items[0]["text"], "Решение Ивана");
        assert_eq!(items[0]["comment"], "Молодец");
        let (status, body) =
            get(&app, &format!("/api/lessons/{p}/homework/works"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["works"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["comment"], Value::Null);
        assert_eq!(
            get(&app, &format!("/api/lessons/{f}/homework/works"), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        // Ученику комментарий его работы теперь тоже виден.
        let (status, body) = get(&app, &works_uri, Some(42)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["works"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["comment"], "Молодец");
        let (status, body) = get(&app, &works_uri, Some(TUTOR_ID)).await;
        assert_eq!(status, StatusCode::OK);
        let items = body["works"].as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["student_name"], "Иван");
        assert_eq!(items[0]["comment"], "Молодец");
        assert_eq!(items[1]["student_name"], "Пётр");
        assert_eq!(items[1]["comment"], Value::Null);

        // Второй ребёнок в группе: его работы и уроки тоже открываются.
        state.db.link_child(olga.id, petr.id).await.unwrap();
        let (status, body) = get(&app, &works_uri, Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = body["works"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["student_name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["Иван", "Пётр"]);
        assert_eq!(
            get(&app, &format!("/api/lessons/{f}/materials"), Some(55)).await.0,
            StatusCode::OK
        );
        state.db.unlink_child(olga.id, petr.id).await.unwrap();
        assert_eq!(
            get(&app, &works_uri, Some(55)).await.1["works"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            get(&app, &format!("/api/lessons/{f}/materials"), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );

        // Отказы на запись родителю сохранены.
        assert_eq!(
            post(&app, &format!("/api/lessons/{p}/materials/start"), Some(55)).await,
            (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
        );
        assert_eq!(
            post(&app, &format!("/api/lessons/{g}/homework/works/clear"), Some(55)).await,
            (StatusCode::FORBIDDEN, err(STUDENT_ONLY))
        );
        assert_eq!(
            upload(
                &app,
                &format!("/api/lessons/{g}/homework/works/upload"),
                Some(55),
                png()
            )
            .await,
            (StatusCode::FORBIDDEN, err(STUDENT_ONLY))
        );
        assert_eq!(
            post_json(
                &app,
                &format!("/api/works/{iwid}/comment"),
                Some(55),
                json!({"comment": "x"})
            )
            .await,
            (StatusCode::FORBIDDEN, err(TUTOR_ONLY))
        );

        // Неактивный ребёнок выпадает из доступа родителя.
        state.db.deactivate_student(42).await.unwrap();
        assert_eq!(
            get(&app, &format!("/api/lessons/{p}/materials"), Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            get(&app, &works_uri, Some(55)).await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
    }

    #[tokio::test]
    async fn parent_download_permissions() {
        let app = testing::app("files-parent-download").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let g = book(state, Who::Group(group.id), tomorrow(config, 12)).await;
        let p = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let olga = parent(&state.db, 55, "Ольга").await;
        state.db.link_child(olga.id, ivan.id).await.unwrap();
        let now = now_utc(config);

        let material = storage::save(&config.uploads_dir, b"material-data").await.unwrap();
        let mid = state
            .db
            .add_material_file(
                p,
                MaterialKind::Document,
                "материал.pdf",
                "application/pdf",
                material.size as i64,
                &material.name,
                None,
                now,
            )
            .await
            .unwrap();
        let homework = storage::save(&config.uploads_dir, b"homework-data").await.unwrap();
        let hid = state
            .db
            .add_homework_file(
                p,
                MaterialKind::Document,
                "задание.pdf",
                "application/pdf",
                homework.size as i64,
                &homework.name,
                None,
                now,
            )
            .await
            .unwrap();
        let work = storage::save(&config.uploads_dir, b"work-data").await.unwrap();
        let iwid = state
            .db
            .add_work_file(
                g,
                ivan.id,
                MaterialKind::Photo,
                "решение.png",
                "image/png",
                work.size as i64,
                &work.name,
                None,
                now,
            )
            .await
            .unwrap();
        let petr_work = storage::save(&config.uploads_dir, b"petr-data").await.unwrap();
        let pwid = state
            .db
            .add_work_file(
                g,
                petr.id,
                MaterialKind::Photo,
                "решение.png",
                "image/png",
                petr_work.size as i64,
                &petr_work.name,
                None,
                now,
            )
            .await
            .unwrap();

        let download = |uri: String, user: Option<i64>| {
            let router = app.router.clone();
            async move {
                testing::call_raw(&router, Method::GET, &uri, user, None, Vec::new()).await
            }
        };
        for (uri, data) in [
            (format!("/api/files/materials/{mid}"), &b"material-data"[..]),
            (format!("/api/files/homework/{hid}"), &b"homework-data"[..]),
            (format!("/api/files/works/{iwid}"), &b"work-data"[..]),
        ] {
            let (status, _, bytes) = download(uri.clone(), Some(55)).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(&bytes[..], data);
        }
        // Работа непривязанного ребёнка выглядит как несуществующий файл.
        let (status, _, bytes) =
            download(format!("/api/files/works/{pwid}"), Some(55)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );
        state.db.link_child(olga.id, petr.id).await.unwrap();
        let (status, _, bytes) =
            download(format!("/api/files/works/{pwid}"), Some(55)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"petr-data");
        state.db.unlink_child(olga.id, petr.id).await.unwrap();
        assert_eq!(
            download(format!("/api/files/works/{pwid}"), Some(55)).await.0,
            StatusCode::NOT_FOUND
        );

        let (status, _, bytes) =
            download(format!("/api/files/materials/{}", mid + 1000), Some(55)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            err("Файл не найден")
        );
        assert_eq!(
            get(&app, &format!("/api/files/materials/{mid}"), Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(&app, &format!("/api/files/materials/{mid}"), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );

        // Неактивный ребёнок: его файлы родителю закрыты.
        state.db.deactivate_student(42).await.unwrap();
        assert_eq!(
            download(format!("/api/files/works/{iwid}"), Some(55)).await.0,
            StatusCode::NOT_FOUND
        );
    }

    #[tokio::test]
    async fn delivery_permissions() {
        let app = testing::app("files-delivery-permissions").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        student(&state.db, 43, "Пётр").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let now = now_utc(config);

        // Дисковой материал и дисковая работа Ивана, плюс текстовая строка.
        let material = storage::save(&config.uploads_dir, b"material-data").await.unwrap();
        let mid = state
            .db
            .add_material_file(
                id,
                MaterialKind::Document,
                "материал.pdf",
                "application/pdf",
                material.size as i64,
                &material.name,
                None,
                now,
            )
            .await
            .unwrap();
        let work = storage::save(&config.uploads_dir, b"work-data").await.unwrap();
        let wid = state
            .db
            .add_work_file(
                id,
                ivan.id,
                MaterialKind::Photo,
                "решение.png",
                "image/png",
                work.size as i64,
                &work.name,
                None,
                now,
            )
            .await
            .unwrap();
        state
            .db
            .add_material(id, MaterialKind::Text, None, None, Some("текст"), now)
            .await
            .unwrap();
        let tid = state.db.materials(id).await.unwrap().last().unwrap().id;

        let file = |source: &str, fid: i64| format!("/api/files/{source}/{fid}");
        for (uri, data) in [
            (file("materials", mid), &b"material-data"[..]),
            (file("works", wid), &b"work-data"[..]),
        ] {
            for user in [Some(TUTOR_ID), Some(42)] {
                let (status, _, bytes) = testing::call_raw(
                    &app.router,
                    Method::GET,
                    &uri,
                    user,
                    None,
                    Vec::new(),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{uri}");
                assert_eq!(&bytes[..], data);
            }
            // Пётр не получатель урока и не владелец работы.
            assert_eq!(
                get(&app, &uri, Some(43)).await,
                (StatusCode::NOT_FOUND, err("Файл не найден"))
            );
        }
        // Текст и неизвестные id — файла нет.
        assert_eq!(
            get(&app, &file("materials", tid), Some(TUTOR_ID)).await,
            (StatusCode::NOT_FOUND, err("Файл не найден"))
        );
        for uri in [
            file("materials", mid + 1000),
            file("homework", mid + 1000),
            file("works", wid + 1000),
        ] {
            assert_eq!(
                get(&app, &uri, Some(TUTOR_ID)).await,
                (StatusCode::NOT_FOUND, err("Файл не найден"))
            );
        }
        assert_eq!(
            get(&app, "/api/files/alien/1", Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            get(&app, "/api/files/materials/abc", Some(TUTOR_ID)).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            get(&app, &file("materials", mid), Some(777)).await,
            (StatusCode::FORBIDDEN, err(STRANGER))
        );
        assert_eq!(
            get(&app, &file("materials", mid), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
    }

    #[tokio::test]
    async fn telegram_file_proxy() {
        let app = testing::app_with_api("files-tg", testing::telegram_stub().await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let now = now_utc(config);
        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("tg-file"),
                None,
                Some("подпись"),
                now,
            )
            .await
            .unwrap();
        let mid = state.db.materials(id).await.unwrap().last().unwrap().id;

        for user in [Some(TUTOR_ID), Some(42)] {
            let (status, headers, bytes) = testing::call_raw(
                &app.router,
                Method::GET,
                &format!("/api/files/materials/{mid}"),
                user,
                None,
                Vec::new(),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(&bytes[..], b"telegram-file-data");
            assert_eq!(headers["content-type"], "application/octet-stream");
            assert!(
                headers["content-disposition"]
                    .to_str()
                    .unwrap()
                    .starts_with("attachment;")
            );
        }

        // Файл больше лимита Telegram: отказ с подсказкой загрузить оригинал.
        state
            .db
            .add_material(id, MaterialKind::Document, Some("too-big"), None, None, now)
            .await
            .unwrap();
        let big = state.db.materials(id).await.unwrap().last().unwrap().id;
        assert_eq!(
            get(&app, &format!("/api/files/materials/{big}"), Some(TUTOR_ID)).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(TOO_BIG_FOR_BROWSER))
        );

        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("hosted-too-big"),
                None,
                None,
                now,
            )
            .await
            .unwrap();
        let legacy = state.db.materials(id).await.unwrap().last().unwrap().id;
        assert_eq!(
            get(
                &app,
                &format!("/api/files/materials/{legacy}"),
                Some(TUTOR_ID)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(TOO_BIG_FOR_BROWSER))
        );
        let (_, list) = get(
            &app,
            &format!("/api/lessons/{id}/materials"),
            Some(TUTOR_ID),
        )
        .await;
        let item = list["materials"].as_array().unwrap().last().unwrap();
        assert_eq!(item["needs_web_upload"], true);
        assert!(item["size"].is_null());

        // Недостижимый Bot API: get_file не отвечает — размер неизвестен.
        let app = testing::app("files-tg-unreachable").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        state
            .db
            .add_material(
                id,
                MaterialKind::Document,
                Some("tg-file"),
                None,
                None,
                now_utc(config),
            )
            .await
            .unwrap();
        let mid = state.db.materials(id).await.unwrap().last().unwrap().id;
        assert_eq!(
            get(&app, &format!("/api/files/materials/{mid}"), Some(TUTOR_ID)).await,
            (StatusCode::INTERNAL_SERVER_ERROR, err("Внутренняя ошибка"))
        );
    }

    #[tokio::test]
    async fn clears_remove_disk_files() {
        let app = testing::app("files-clears").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let petr = student(&state.db, 43, "Пётр").await;
        let group = state.db.upsert_group("Python").await.unwrap();
        state.db.toggle_member(group.id, ivan.id).await.unwrap();
        state.db.toggle_member(group.id, petr.id).await.unwrap();
        let id = book(state, Who::Group(group.id), tomorrow(config, 12)).await;

        // По файлу: материал, задание и работа каждого ученика.
        post(&app, &format!("/api/lessons/{id}/materials/start"), Some(TUTOR_ID)).await;
        upload(
            &app,
            &format!("/api/lessons/{id}/materials/upload"),
            Some(TUTOR_ID),
            png(),
        )
        .await;
        post(&app, &format!("/api/lessons/{id}/homework/start"), Some(TUTOR_ID)).await;
        upload(
            &app,
            &format!("/api/lessons/{id}/homework/upload"),
            Some(TUTOR_ID),
            upload_body("задание.pdf", "application/pdf", b"pdf-data", None),
        )
        .await;
        for user in [42, 43] {
            post(&app, &format!("/api/lessons/{id}/homework/submit"), Some(user)).await;
            upload(
                &app,
                &format!("/api/lessons/{id}/homework/works/upload"),
                Some(user),
                png(),
            )
            .await;
        }
        let material_name = state.db.materials(id).await.unwrap()[0]
            .path
            .clone()
            .unwrap();
        let homework_name = state.db.homework(id).await.unwrap()[0]
            .path
            .clone()
            .unwrap();
        let ivan_name = state.db.student_works(id, ivan.id).await.unwrap()[0]
            .path
            .clone()
            .unwrap();
        let petr_name = state.db.student_works(id, petr.id).await.unwrap()[0]
            .path
            .clone()
            .unwrap();

        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/materials/clear"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(!storage::path(&config.uploads_dir, &material_name).exists());
        assert_eq!(state.db.material_count(id).await.unwrap(), 0);
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/clear"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(!storage::path(&config.uploads_dir, &homework_name).exists());
        assert_eq!(state.db.homework_count(id).await.unwrap(), 0);

        // Ученик стирает только свои работы: файл и работа Петра целы.
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/works/clear"), Some(42)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert!(!storage::path(&config.uploads_dir, &ivan_name).exists());
        assert_eq!(state.db.student_work_count(id, ivan.id).await.unwrap(), 0);
        assert_eq!(state.db.student_work_count(id, petr.id).await.unwrap(), 1);
        assert!(storage::path(&config.uploads_dir, &petr_name).exists());
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/homework/works/clear"), Some(TUTOR_ID)).await,
            (StatusCode::FORBIDDEN, err(STUDENT_ONLY))
        );

        // Отменённый урок: все три очистки запрещены.
        let gone = book(state, Who::Group(group.id), tomorrow(config, 14)).await;
        state.db.cancel_lesson(gone).await.unwrap();
        let cancelled = (StatusCode::CONFLICT, err("Урок отменён"));
        assert_eq!(
            post(&app, &format!("/api/lessons/{gone}/materials/clear"), Some(TUTOR_ID)).await,
            cancelled
        );
        assert_eq!(
            post(&app, &format!("/api/lessons/{gone}/homework/clear"), Some(TUTOR_ID)).await,
            cancelled
        );
        assert_eq!(
            post(&app, &format!("/api/lessons/{gone}/homework/works/clear"), Some(42)).await,
            cancelled
        );

        // Прошедший урок: материалы нельзя, задание можно.
        let now = chrono::Utc::now();
        let past = UtcInterval::new(now - TimeDelta::hours(2), now - TimeDelta::hours(1));
        let Booking::Added(lessons) = state
            .db
            .add_lessons(Who::Group(group.id), &[past])
            .await
            .unwrap()
        else {
            panic!("свободное время должно записаться");
        };
        let late = lessons[0].id;
        assert_eq!(
            post(&app, &format!("/api/lessons/{late}/materials/clear"), Some(TUTOR_ID)).await,
            (StatusCode::CONFLICT, err("Урок уже прошёл"))
        );
        assert_eq!(
            post(&app, &format!("/api/lessons/{late}/homework/clear"), Some(TUTOR_ID)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );

        assert_eq!(
            post(&app, &format!("/api/lessons/{}/materials/clear", id + 1000), Some(TUTOR_ID))
                .await,
            (StatusCode::NOT_FOUND, err("Урок не найден"))
        );
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/materials/clear"), None).await,
            (StatusCode::UNAUTHORIZED, err(NO_AUTH))
        );
    }

    #[tokio::test]
    async fn send_materials_local_file() {
        let app =
            testing::app_with_api("files-send-local", testing::telegram_stub().await).await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        post(&app, &format!("/api/lessons/{id}/materials/start"), Some(TUTOR_ID)).await;
        let (status, _) = upload(
            &app,
            &format!("/api/lessons/{id}/materials/upload"),
            Some(TUTOR_ID),
            png(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);

        // Вся цепочка сервис → notify → InputFile::file доходит до Bot API.
        assert_eq!(
            post(&app, &format!("/api/lessons/{id}/materials/send"), Some(TUTOR_ID)).await,
            (StatusCode::OK, json!({"message": "Материалы отправлены"}))
        );
    }

    #[tokio::test]
    async fn work_comment_set_and_clear() {
        let app = testing::app("files-work-comment").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        state
            .db
            .add_work(id, ivan.id, MaterialKind::Text, None, Some("Решение"), now_utc(config))
            .await
            .unwrap();
        let wid = state.db.works(id).await.unwrap()[0].id;
        let uri = format!("/api/works/{wid}/comment");
        let comment = || {
            let state = state;
            async move {
                state.db.student_work_details(id, ivan.id).await.unwrap()[0].comment.clone()
            }
        };

        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"comment": "  Молодец  "})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(comment().await, Some("Молодец".into()));
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"comment": "Исправлено"})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(comment().await, Some("Исправлено".into()));
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"comment": null})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(comment().await, None);
        // Пустое после обрезки стирает комментарий.
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"comment": "   "})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(comment().await, None);
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"comment": "Текст"})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        // Отсутствие поля тоже снимает комментарий.
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({})).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        assert_eq!(comment().await, None);
        assert_eq!(
            post_json(&app, &uri, Some(TUTOR_ID), json!({"comment": 5})).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
        assert_eq!(
            post_json(
                &app,
                &format!("/api/works/{}/comment", wid + 1000),
                Some(TUTOR_ID),
                json!({"comment": "Текст"})
            )
            .await,
            (StatusCode::NOT_FOUND, err("Работа не найдена"))
        );

        // Роли и битый путь.
        parent(&state.db, 55, "Ольга").await;
        let valid = json!({"comment": "Текст"});
        for (user, status, text) in [
            (Some(42), StatusCode::FORBIDDEN, TUTOR_ONLY),
            (Some(55), StatusCode::FORBIDDEN, TUTOR_ONLY),
            (None, StatusCode::UNAUTHORIZED, NO_AUTH),
        ] {
            assert_eq!(
                testing::call(&app.router, Method::POST, &uri, user, Some(valid.clone())).await,
                (status, err(text))
            );
        }
        assert_eq!(
            post_json(&app, "/api/works/abc/comment", Some(TUTOR_ID), valid).await,
            (StatusCode::BAD_REQUEST, err(BAD))
        );
    }

    #[tokio::test]
    async fn two_tutors_files_are_404() {
        let app = testing::app("files-two-tutors").await;
        let other = second_tutor(&app).await;
        let b = app.state.db.scoped(other);
        let boy = student(&b, 77, "Чужой").await;
        let lesson = book_for(
            &app,
            other,
            Who::Student(boy.id),
            tomorrow(&app.state.config, 10),
        )
        .await;

        // Чужой кабинет загружает материал в свой урок.
        assert_eq!(
            post(&app, &format!("/api/lessons/{lesson}/materials/start"), Some(other)).await,
            (StatusCode::NO_CONTENT, Value::Null)
        );
        let (status, body) = upload(
            &app,
            &format!("/api/lessons/{lesson}/materials/upload"),
            Some(other),
            png(),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let mid = body["id"].as_i64().unwrap();

        // Для репетитора A чужой файл, урок и архив выглядят как несуществующие.
        let check = |uri: String, missing: String| {
            let router = app.router.clone();
            async move {
                let (status, _, body) = testing::call_raw(
                    &router,
                    Method::GET,
                    &uri,
                    Some(TUTOR_ID),
                    None,
                    Vec::new(),
                )
                .await;
                let (missing_status, _, missing_body) = testing::call_raw(
                    &router,
                    Method::GET,
                    &missing,
                    Some(TUTOR_ID),
                    None,
                    Vec::new(),
                )
                .await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
                assert_eq!((status, body), (missing_status, missing_body), "{uri}");
            }
        };
        check(
            format!("/api/files/materials/{mid}"),
            "/api/files/materials/999999".into(),
        )
        .await;
        check(
            format!("/api/lessons/{lesson}/materials"),
            "/api/lessons/999999/materials".into(),
        )
        .await;
        check(
            format!("/api/lessons/{lesson}/files/materials/zip"),
            "/api/lessons/999999/files/materials/zip".into(),
        )
        .await;

        // Владелец кабинета видит и скачивает свой материал.
        let (status, _, bytes) = testing::call_raw(
            &app.router,
            Method::GET,
            &format!("/api/files/materials/{mid}"),
            Some(other),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(&bytes[..], b"png-data");
        let (status, body) =
            get(&app, &format!("/api/lessons/{lesson}/materials"), Some(other)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body["materials"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == mid)
        );

        // Архив владельца содержит его файл, а не пустой список.
        let (status, headers, bytes) = testing::call_raw(
            &app.router,
            Method::GET,
            &format!("/api/lessons/{lesson}/files/materials/zip"),
            Some(other),
            None,
            Vec::new(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
        let mut zip = async_zip::base::read1::seek::ZipArchiveReader::open(
            futures_lite::io::Cursor::new(bytes),
        )
        .await
        .unwrap();
        assert_eq!(zip.cdrs().len(), 1);
        let mut entry = zip.file(0).await.unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, b"png-data");
    }
}
