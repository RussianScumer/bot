//! Архив файлов урока: `GET /lessons/{id}/files/{source}/zip`. Отбор строк и
//! проверка доступа — как у списков файлов (`files::list_access`), отдача —
//! один ZIP-поток: файлы с диска и из Telegram льются в него по мере чтения,
//! в памяти держится только текущий кусок.
use super::files;
use crate::{
    config::Config,
    db::{AttachmentSource, Db},
    models::Material,
    storage,
    web::{
        AppState,
        auth::Caller,
        error::ApiError,
        extract::{ApiPath, BAD_REQUEST},
    },
};
use anyhow::Context as _;
use axum::{
    body::{Body, Bytes},
    extract::State,
    http::{HeaderValue, header},
    response::{IntoResponse, Response},
};
use futures_lite::{StreamExt, stream::poll_fn};
use std::{
    collections::HashSet,
    io,
    path::PathBuf,
    pin::Pin,
    task::{Context, Poll},
};
use teloxide::{net::Download, prelude::Requester};
use tokio::io::AsyncWrite;
use tokio_util::{compat::FuturesAsyncWriteCompatExt, sync::PollSender};

/// Ответ на скачивание архива: ZIP-поток, имя файла в Content-Disposition.
pub async fn archive(
    State(state): State<AppState>,
    caller: Caller,
    ApiPath((id, source)): ApiPath<(i64, String)>,
) -> Result<Response, ApiError> {
    let source = AttachmentSource::from_route(&source)
        .ok_or_else(|| ApiError::BadRequest(BAD_REQUEST.into()))?;
    let view = files::list_access(&caller, id).await?;
    let rows = match source {
        AttachmentSource::Materials => caller.db.materials(id).await?,
        AttachmentSource::Homework => caller.db.homework(id).await?,
        AttachmentSource::Works => match view {
            files::ListView::Tutor => caller.db.works(id).await?,
            files::ListView::Student(student) => {
                caller.db.student_work_details(id, student.id).await?
            }
            files::ListView::Parent(children) => {
                let mut works = Vec::new();
                for child in &children {
                    works.extend(caller.db.student_work_details(id, child.id).await?);
                }
                works
            }
        }
        .iter()
        .map(Material::from)
        .collect(),
    };
    let planned = plan_files(&caller.db, &caller.config, &state.bot, source, rows).await?;

    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    let error_sender = sender.clone();
    let bot = state.bot.clone();
    tokio::spawn(async move {
        if let Err(err) = write_archive(ZipSink::new(sender), bot, planned).await {
            log::error!("Не удалось собрать архив файлов урока: {err:#}");
            // Ошибку отдаём телом: клиент увидит сбой потока, а не битый ZIP.
            let _ = error_sender.send(Err(io::Error::other(err))).await;
        }
    });

    let mut response = Body::from_stream(poll_fn(move |cx| receiver.poll_recv(cx))).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        storage::content_disposition(&archive_filename(source, id))
            .parse()
            .unwrap_or(HeaderValue::from_static("attachment")),
    );
    Ok(response)
}

/// Имя архива: источник и id урока.
fn archive_filename(source: AttachmentSource, lesson_id: i64) -> String {
    let label = match source {
        AttachmentSource::Materials => "материалы",
        AttachmentSource::Homework => "домашнее-задание",
        AttachmentSource::Works => "работы",
    };
    format!("{label}-{lesson_id}.zip")
}

/// Что положить в архив: имя внутри ZIP и откуда взять байты.
struct Planned {
    name: String,
    source: FileSource,
}

enum FileSource {
    Disk(PathBuf),
    Telegram(String),
}

/// Отбирает файловые строки и заранее проверяет, что архив можно начать:
/// дисковые файлы существуют, Telegram знает каждый file_id. Текстовые строки
/// и известные слишком большие Telegram-файлы пропускаются. Любая другая
/// ошибка Bot API валит запрос целиком, а не теряется молча.
async fn plan_files(
    db: &Db,
    config: &Config,
    bot: &teloxide::Bot,
    attachment_source: AttachmentSource,
    rows: Vec<Material>,
) -> Result<Vec<Planned>, ApiError> {
    let mut files = Vec::new();
    for row in rows {
        let Material {
            id,
            file_id,
            path,
            filename,
            size,
            ..
        } = row;
        if let Some(name) = path {
            let path = storage::path(&config.uploads_dir, &name);
            tokio::fs::metadata(&path).await.map_err(|err| {
                ApiError::Internal(
                    anyhow::Error::new(err)
                        .context(format!("файл архива {} недоступен", path.display())),
                )
            })?;
            files.push((filename, FileSource::Disk(path)));
            continue;
        }
        let Some(file_id) = file_id else {
            // Текстовая строка: файла нет.
            continue;
        };
        // Размер уже известен и превышает предел скачивания Bot API.
        if size.is_some_and(storage::exceeds_telegram_download_limit) {
            continue;
        }
        match bot
            .get_file(teloxide::types::FileId(file_id.as_str().to_owned()))
            .await
        {
            Ok(file) if file.size == u32::MAX => {
                files.push((filename, FileSource::Telegram(file.path)));
            }
            Ok(file) if storage::exceeds_telegram_download_limit(i64::from(file.size)) => {
                db.mark_oversized_attachment(
                    attachment_source,
                    id,
                    &file_id,
                    i64::from(file.size),
                )
                .await?;
            }
            Ok(file) => files.push((filename, FileSource::Telegram(file.path))),
            Err(err) if storage::telegram_file_too_big(&err) => {
                // Старая строка без размера: Bot API сам сказал, что файл велик.
                db.mark_oversized_attachment(
                    attachment_source,
                    id,
                    &file_id,
                    storage::TELEGRAM_OVERSIZE_UNKNOWN,
                )
                .await?;
            }
            Err(_) => {
                return Err(ApiError::Internal(anyhow::anyhow!(
                    "Telegram не вернул файл {id}"
                )));
            }
        }
    }
    let mut used = HashSet::new();
    Ok(files
        .into_iter()
        .map(|(filename, source)| Planned {
            name: unique_filename(filename.as_deref().unwrap_or("файл"), &mut used),
            source,
        })
        .collect())
}

/// Пишет ZIP в `writer` по мере чтения файлов. Ошибка обрывает запись:
/// поток ответа получает её телом, а не молчаливое пустое место.
async fn write_archive<W>(writer: W, bot: teloxide::Bot, files: Vec<Planned>) -> anyhow::Result<()>
where
    W: AsyncWrite + Unpin + Send,
{
    let mut zip = async_zip::tokio::write::ZipFileWriter::with_tokio(writer);
    for file in files {
        let entry = async_zip::ZipEntryBuilder::new(
            async_zip::ZipString::from(file.name),
            async_zip::Compression::Deflate,
        );
        let mut entry = zip.write_entry_stream(entry).await?;
        match file.source {
            FileSource::Disk(path) => {
                let mut source = tokio::fs::File::open(&path)
                    .await
                    .with_context(|| format!("файл архива {} недоступен", path.display()))?;
                let mut sink = (&mut entry).compat_write();
                tokio::io::copy(&mut source, &mut sink).await?;
            }
            FileSource::Telegram(path) => {
                let chunks = bot.download_file_stream(&path).map(|chunk| {
                    chunk.map_err(|_| io::Error::other("Telegram прервал передачу файла"))
                });
                let mut source = tokio_util::io::StreamReader::new(chunks);
                let mut sink = (&mut entry).compat_write();
                tokio::io::copy(&mut source, &mut sink).await?;
            }
        }
        entry.close().await?;
    }
    zip.close().await?;
    Ok(())
}

/// Отдаёт байты ZIP в ответ ограниченной очереди: backpressure не даёт
/// вычитать файл быстрее, чем клиент принимает архив.
struct ZipSink {
    sender: PollSender<io::Result<Bytes>>,
}

impl ZipSink {
    fn new(sender: tokio::sync::mpsc::Sender<io::Result<Bytes>>) -> Self {
        ZipSink {
            sender: PollSender::new(sender),
        }
    }
}

impl AsyncWrite for ZipSink {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.sender.poll_reserve(cx) {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Ok(())) => {}
            Poll::Ready(Err(_)) => return Poll::Ready(Err(closed())),
        }
        match self.sender.send_item(Ok(Bytes::copy_from_slice(buf))) {
            Ok(()) => Poll::Ready(Ok(buf.len())),
            Err(_) => Poll::Ready(Err(closed())),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.sender.close();
        Poll::Ready(Ok(()))
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "получатель архива закрыт")
}

/// Имя внутри ZIP: только последний компонент пути, без управляющих символов
/// и символов, недопустимых в именах Windows.
fn clean_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let mut name: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| {
            if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while name.ends_with(' ') || name.ends_with('.') {
        name.pop();
    }
    let name = name.trim();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        "файл".to_string()
    } else {
        name.to_string()
    }
}

/// Уникальное имя внутри ZIP: повтор получает суффикс `_2`, `_3`, ….
/// Сравнение без учёта регистра: распаковка в Windows не различает `A` и `a`.
fn unique_filename(raw: &str, used: &mut HashSet<String>) -> String {
    let base = clean_filename(raw);
    let mut name = base.clone();
    let mut counter = 2;
    while !used.insert(name.to_lowercase()) {
        name = match base.rsplit_once('.') {
            Some((stem, extension)) if !stem.is_empty() => {
                format!("{stem}_{counter}.{extension}")
            }
            _ => format!("{base}_{counter}"),
        };
        counter += 1;
    }
    name
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::MaterialKind;
    use crate::models::Who;
    use crate::service::now_utc;
    use crate::web::testing;
    use axum::http::{Method, StatusCode};
    use futures_lite::AsyncReadExt as _;
    use tokio::io::AsyncReadExt as _;

    #[test]
    fn filenames_are_sanitized() {
        assert_eq!(clean_filename("../../etc/passwd"), "passwd");
        assert_eq!(clean_filename("C:\\Users\\репетитор\\кот.png"), "кот.png");
        assert_eq!(clean_filename("задание\n.pdf"), "задание.pdf");
        assert_eq!(clean_filename("a:b?c*.txt"), "a_b_c_.txt");
        assert_eq!(clean_filename("  ..  "), "файл");
        assert_eq!(clean_filename(""), "файл");
    }

    #[test]
    fn duplicate_filenames_get_suffixes() {
        let mut used = HashSet::new();
        let names: Vec<String> = ["кот.png", "кот.png", "кот.png", "решение", "решение"]
            .into_iter()
            .map(|name| unique_filename(name, &mut used))
            .collect();
        assert_eq!(
            names,
            ["кот.png", "кот_2.png", "кот_3.png", "решение", "решение_2"]
        );
    }

    #[tokio::test]
    async fn known_oversized_rows_are_skipped_without_api_call() {
        let app = crate::web::testing::app("file-archives-oversize").await;
        let rows = vec![
            Material {
                id: 1,
                kind: MaterialKind::Document,
                file_id: Some("legacy".into()),
                text: None,
                path: None,
                filename: Some("большой.pdf".into()),
                mime: Some("application/pdf".into()),
                size: Some(storage::TELEGRAM_OVERSIZE_UNKNOWN),
            },
            Material {
                id: 2,
                kind: MaterialKind::Text,
                file_id: None,
                text: Some("Читать главу".into()),
                path: None,
                filename: None,
                mime: None,
                size: None,
            },
        ];
        let planned = plan_files(
            &app.state.db,
            &app.state.config,
            &app.state.bot,
            AttachmentSource::Materials,
            rows,
        )
        .await
        .unwrap();
        assert!(planned.is_empty());
    }

    #[tokio::test]
    async fn archive_route_checks_access_and_marks_legacy_telegram_files() {
        let app = testing::app_with_api("archives-route", testing::telegram_stub().await).await;
        let state = &app.state;
        let student = testing::student(&state.db, 42, "Студент").await;
        testing::student(&state.db, 43, "Другой").await;
        let lesson = testing::book(
            state,
            Who::Student(student.id),
            testing::tomorrow(&state.config, 10),
        )
        .await;
        for file in ["tg-file", "hosted-too-big"] {
            state
                .db
                .add_material(
                    lesson,
                    MaterialKind::Document,
                    Some(file),
                    None,
                    None,
                    now_utc(&state.config),
                )
                .await
                .unwrap();
        }
        let url = format!("/api/lessons/{lesson}/files/materials/zip");
        let (status, _, _) =
            testing::call_raw(&app.router, Method::GET, &url, Some(43), None, vec![]).await;
        assert!(status.is_client_error());
        let (status, headers, body) =
            testing::call_raw(&app.router, Method::GET, &url, Some(42), None, vec![]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
        let mut zip = async_zip::base::read1::seek::ZipArchiveReader::open(
            futures_lite::io::Cursor::new(body),
        )
        .await
        .unwrap();
        assert_eq!(zip.cdrs().len(), 1);
        let mut entry = zip.file(0).await.unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).await.unwrap();
        assert_eq!(data, b"telegram-file-data");
        assert_eq!(
            state.db.materials(lesson).await.unwrap()[1].size,
            Some(storage::TELEGRAM_OVERSIZE_UNKNOWN),
        );
    }

    #[tokio::test]
    async fn streams_zip_with_unique_names() {
        let dir = std::env::temp_dir().join(format!("bot-test-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        tokio::fs::create_dir_all(&dir).await.unwrap();
        let first = dir.join("first");
        let second = dir.join("second");
        tokio::fs::write(&first, b"first-data").await.unwrap();
        tokio::fs::write(&second, b"second-data").await.unwrap();
        let mut used = HashSet::new();
        let planned = vec![
            Planned {
                name: unique_filename("кот.png", &mut used),
                source: FileSource::Disk(first),
            },
            Planned {
                name: unique_filename("кот.png", &mut used),
                source: FileSource::Disk(second),
            },
        ];

        let (mut reader, writer) = tokio::io::duplex(64 * 1024);
        let task = tokio::spawn(write_archive(writer, teloxide::Bot::new("0:test"), planned));
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).await.unwrap();
        task.await.unwrap().unwrap();

        let mut archive = async_zip::base::read1::seek::ZipArchiveReader::open(
            futures_lite::io::Cursor::new(bytes),
        )
        .await
        .unwrap();
        let entries: Vec<String> = archive
            .cdrs()
            .iter()
            .map(|cdr| String::from_utf8(cdr.insecure_file_name.as_bytes().to_vec()).unwrap())
            .collect();
        assert_eq!(entries, ["кот.png", "кот_2.png"]);
        for (index, expected) in [(0, &b"first-data"[..]), (1, &b"second-data"[..])] {
            let mut entry = archive.file(index).await.unwrap();
            let mut data = Vec::new();
            entry.read_to_end(&mut data).await.unwrap();
            assert_eq!(&data, expected);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
