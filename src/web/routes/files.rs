//! Файлы из браузера: материалы, задания и работы учеников — загрузка, текстовые
//! добавления, списки, очистка и отдача файлов (с диска потоком, из Telegram прокси).
use crate::{
    bot::role::Role,
    models::{Material, MaterialKind, Student},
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

/// Telegram-файл больше лимита браузера: отдаём отказ с подсказкой открыть в боте.
pub const TOO_BIG_FOR_BROWSER: &str = "Файл больше 20 МБ — откройте его через бота";

/// Файл или текст в списках: url есть у любой файловой строки, у текста — null.
#[derive(Serialize)]
pub struct FileItem {
    id: i64,
    kind: MaterialKind,
    text: Option<String>,
    filename: Option<String>,
    mime: Option<String>,
    size: Option<i64>,
    url: Option<String>,
}

impl FileItem {
    fn new(source: &str, m: &Material) -> Self {
        FileItem {
            id: m.id,
            kind: m.kind,
            text: m.text.clone(),
            filename: m.filename.clone(),
            mime: m.mime.clone(),
            size: m.size,
            url: (m.file_id.is_some() || m.path.is_some())
                .then(|| format!("/api/files/{source}/{}", m.id)),
        }
    }
}

/// Работа ученика: файл плюс имя ученика.
#[derive(Serialize)]
pub struct WorkItem {
    #[serde(flatten)]
    item: FileItem,
    student_name: String,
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
async fn parse_upload(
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

/// Загрузка файла материала: черновик материалов этого урока у репетитора.
pub async fn upload_material(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let (filename, mime, bytes, caption) = parse_upload(multipart).await?;
    let id = service::lessons::add_material_file(
        &state.config,
        &state.db,
        id,
        &filename,
        &mime,
        &bytes,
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

/// Загрузка файла задания: черновик задания этого урока у репетитора.
pub async fn upload_homework(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let (filename, mime, bytes, caption) = parse_upload(multipart).await?;
    let id = service::homework::add_homework_file(
        &state.config,
        &state.db,
        id,
        &filename,
        &mime,
        &bytes,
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
    State(state): State<AppState>,
    StudentCaller(student): StudentCaller,
    ApiPath(id): ApiPath<i64>,
    multipart: Multipart,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let (filename, mime, bytes, caption) = parse_upload(multipart).await?;
    let id = service::homework::add_work_file(
        &state.config,
        &state.db,
        &student,
        id,
        &filename,
        &mime,
        &bytes,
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
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TextBody>,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Неверный запрос".into()));
    }
    let id = service::lessons::add_material_text(&state.config, &state.db, id, text).await??;
    Ok((StatusCode::CREATED, Json(Added { id, url: None })))
}

/// Текстовое задание из браузера.
pub async fn text_homework(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TextBody>,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Неверный запрос".into()));
    }
    let id = service::homework::add_homework_text(&state.config, &state.db, id, text).await??;
    Ok((StatusCode::CREATED, Json(Added { id, url: None })))
}

/// Текстовая работа из браузера.
pub async fn text_work(
    State(state): State<AppState>,
    StudentCaller(student): StudentCaller,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<TextBody>,
) -> Result<(StatusCode, Json<Added>), ApiError> {
    let text = body.text.trim();
    if text.is_empty() {
        return Err(ApiError::BadRequest("Неверный запрос".into()));
    }
    let id =
        service::homework::add_work_text(&state.config, &state.db, &student, id, text).await??;
    Ok((StatusCode::CREATED, Json(Added { id, url: None })))
}

/// «Готово» репетитора: черновик материалов заканчивается, без уведомления.
pub async fn finish_materials(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::lessons::finish_materials(&state.config, &state.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Удаляет материалы урока вместе с файлами на диске.
pub async fn clear_materials(
    State(state): State<AppState>,
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::lessons::clear_materials(&state.config, &state.db, id).await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Удаляет работы ученика у урока вместе с файлами на диске.
pub async fn clear_works(
    State(state): State<AppState>,
    StudentCaller(student): StudentCaller,
    ApiPath(id): ApiPath<i64>,
) -> Result<StatusCode, ApiError> {
    service::homework::clear_student_works(&state.config, &state.db, &student, id).await??;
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
    _tutor: Tutor,
    ApiPath(id): ApiPath<i64>,
    ApiJson(body): ApiJson<WorkCommentBody>,
) -> Result<StatusCode, ApiError> {
    service::homework::set_work_comment(
        &state.bot,
        &state.config,
        &state.db,
        id,
        body.comment.as_deref(),
    )
    .await??;
    Ok(StatusCode::NO_CONTENT)
}

/// Доступ к спискам урока: урок существует, ученику — только его урок.
/// Возвращает ученика-вызывающего; `None` у репетитора.
async fn list_access(
    state: &AppState,
    caller: Caller,
    id: i64,
) -> Result<Option<Student>, ApiError> {
    let student = match caller.role {
        Role::Tutor => None,
        Role::Student(student) => Some(student),
        Role::Parent(_) => return Err(ApiError::Forbidden(auth::PARENT_READ_ONLY)),
        Role::Stranger => return Err(ApiError::Forbidden(auth::STRANGER)),
    };
    if state.db.lesson(id).await?.is_none() {
        return Err(Refusal::NotFound("Урок не найден").into());
    }
    if let Some(student) = &student
        && !state
            .db
            .lesson_recipients(id)
            .await?
            .contains(&student.user_id)
    {
        return Err(Refusal::NotFound("Урок не найден").into());
    }
    Ok(student)
}

/// Материалы урока: репетитору и ученикам урока.
pub async fn list_materials(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Materials>, ApiError> {
    list_access(&state, caller, id).await?;
    let materials = state.db.materials(id).await?;
    Ok(Json(Materials {
        materials: materials
            .iter()
            .map(|m| FileItem::new("materials", m))
            .collect(),
    }))
}

/// Задание урока: репетитору и ученикам урока.
pub async fn list_homework(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Homework>, ApiError> {
    list_access(&state, caller, id).await?;
    let homework = state.db.homework(id).await?;
    Ok(Json(Homework {
        homework: homework.iter().map(|m| FileItem::new("homework", m)).collect(),
    }))
}

/// Работы урока: репетитору все с именами учеников, ученику только свои.
pub async fn list_works(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath(id): ApiPath<i64>,
) -> Result<Json<Works>, ApiError> {
    let student = list_access(&state, caller, id).await?;
    let works = match student {
        None => state
            .db
            .works(id)
            .await?
            .iter()
            .map(|w| WorkItem {
                item: FileItem::new("works", &Material::from(w)),
                student_name: w.student_name.clone(),
            })
            .collect(),
        Some(student) => state
            .db
            .student_works(id, student.id)
            .await?
            .iter()
            .map(|m| WorkItem {
                item: FileItem::new("works", m),
                student_name: student.name.clone(),
            })
            .collect(),
    };
    Ok(Json(Works { works }))
}

/// Отдача файла: с диска потоком, из Telegram — прокси через get_file.
/// Репетитору можно всё; ученику — материалы и ДЗ его уроков и только свои работы.
pub async fn download(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath((source, id)): ApiPath<(String, i64)>,
) -> Result<Response, ApiError> {
    // Родителю файлы пока закрыты: if let ниже не покрывает Parent, отказываем явно.
    if matches!(caller.role, Role::Parent(_)) {
        return Err(ApiError::Forbidden(auth::PARENT_READ_ONLY));
    }
    let row = match source.as_str() {
        "materials" => state.db.material_file(id).await?,
        "homework" => state.db.homework_file(id).await?,
        "works" => state.db.work_file(id).await?,
        _ => return Err(ApiError::BadRequest("Неверный запрос".into())),
    };
    let Some((owner_id, material)) = row else {
        return Err(Refusal::NotFound("Файл не найден").into());
    };
    if let Role::Student(student) = &caller.role {
        let allowed = match source.as_str() {
            "works" => owner_id == student.id,
            _ => state
                .db
                .lesson_recipients(owner_id)
                .await?
                .contains(&student.user_id),
        };
        if !allowed {
            return Err(Refusal::NotFound("Файл не найден").into());
        }
    }
    if let Some(name) = &material.path {
        // Файл на диске: поток с заголовками из базы, как у файлов ответов тестов.
        let path = storage::path(&state.config.uploads_dir, name);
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
    // Файл в Telegram: узнаём размер и путь, большие браузеру не отдаём.
    let file = state
        .bot
        .get_file(file_id.as_str())
        .await
        .map_err(|_| Refusal::Invalid(TOO_BIG_FOR_BROWSER.into()))?;
    if file.size as usize > storage::MAX_SIZE {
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
            auth::{NO_AUTH, PARENT_READ_ONLY, STRANGER, STUDENT_ONLY, TUTOR_ONLY},
            testing::{self, TUTOR_ID, book, parent, student, tomorrow, upload_body},
        },
    };
    use axum::http::{Method, StatusCode};
    use chrono::TimeDelta;
    use serde_json::{Value, json};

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
        let app = testing::app("files-type-size").await;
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
        assert_eq!(
            upload(
                &app,
                &uri,
                Some(TUTOR_ID),
                upload_body("big.png", "image/png", &vec![0u8; storage::MAX_SIZE + 1], None)
            )
            .await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(storage::TOO_BIG))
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
            .add_material(id, MaterialKind::Text, None, Some("Читать гл. 1"), now)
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
    async fn parent_rejected() {
        let app = testing::app("files-parent").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        testing::parent(&state.db, 55, "Ольга").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        let now = now_utc(config);
        state
            .db
            .add_material(id, MaterialKind::Text, None, Some("Читать гл. 1"), now)
            .await
            .unwrap();
        state
            .db
            .add_homework(id, MaterialKind::Text, None, Some("Задача 1"), now)
            .await
            .unwrap();
        state
            .db
            .add_work(id, ivan.id, MaterialKind::Text, None, Some("Решение"), now)
            .await
            .unwrap();
        let read_only = (StatusCode::FORBIDDEN, err(PARENT_READ_ONLY));
        for uri in [
            format!("/api/lessons/{id}/materials"),
            format!("/api/lessons/{id}/homework"),
            format!("/api/lessons/{id}/homework/works"),
        ] {
            assert_eq!(get(&app, &uri, Some(55)).await, read_only);
        }
        // Отдача файлов: отказ по роли раньше поиска файла.
        let mid = state.db.materials(id).await.unwrap()[0].id;
        let hid = state.db.homework(id).await.unwrap()[0].id;
        let wid = state.db.works(id).await.unwrap()[0].id;
        for uri in [
            format!("/api/files/materials/{mid}"),
            format!("/api/files/homework/{hid}"),
            format!("/api/files/works/{wid}"),
        ] {
            assert_eq!(get(&app, &uri, Some(55)).await, read_only);
        }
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
            .add_material(id, MaterialKind::Text, None, Some("текст"), now)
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
            .add_material(id, MaterialKind::Document, Some("tg-file"), Some("подпись"), now)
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

        // Файл больше лимита: отказ с подсказкой открыть через бота.
        state
            .db
            .add_material(id, MaterialKind::Document, Some("too-big"), None, now)
            .await
            .unwrap();
        let big = state.db.materials(id).await.unwrap().last().unwrap().id;
        assert_eq!(
            get(&app, &format!("/api/files/materials/{big}"), Some(TUTOR_ID)).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(TOO_BIG_FOR_BROWSER))
        );

        // Недостижимый Bot API: get_file не отвечает — тот же отказ.
        let app = testing::app("files-tg-unreachable").await;
        let (state, config) = (&app.state, &app.state.config);
        let ivan = student(&state.db, 42, "Иван").await;
        let id = book(state, Who::Student(ivan.id), tomorrow(config, 10)).await;
        state
            .db
            .add_material(id, MaterialKind::Document, Some("tg-file"), None, now_utc(config))
            .await
            .unwrap();
        let mid = state.db.materials(id).await.unwrap().last().unwrap().id;
        assert_eq!(
            get(&app, &format!("/api/files/materials/{mid}"), Some(TUTOR_ID)).await,
            (StatusCode::UNPROCESSABLE_ENTITY, err(TOO_BIG_FOR_BROWSER))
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
}