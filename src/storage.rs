//! Дисковое хранилище загруженных файлов: случайные имена, лимит размера,
//! проверка типа. Один модуль на ответы тестов и материалы/ДЗ из браузера
//! (TESTS_PLAN.md и WEB_BROWSER_PLAN.md): кто внедряется первым, тот и строит.

use anyhow::{Context, Result, bail};
use axum::extract::multipart::Field;
use rand::distr::{Alphanumeric, SampleString};
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;

/// Предел размера файла, как у Bot API.
pub const MAX_SIZE: usize = 20 * 1024 * 1024;
pub const TOO_BIG: &str = "Файл больше 20 МБ";
pub const BAD_TYPE: &str = "Такой тип файла не поддерживается";

/// Telegram отказал в скачивании из-за размера, точное число байт неизвестно.
pub const TELEGRAM_OVERSIZE_UNKNOWN: i64 = -1;

pub fn exceeds_telegram_download_limit(size: i64) -> bool {
    size == TELEGRAM_OVERSIZE_UNKNOWN || size > MAX_SIZE as i64
}

pub fn telegram_file_too_big(err: &teloxide::RequestError) -> bool {
    matches!(err, teloxide::RequestError::Api(teloxide::ApiError::Unknown(message))
        if message.eq_ignore_ascii_case("Bad Request: file is too big")
            || message.eq_ignore_ascii_case("file is too big"))
}

/// Отказ потоковой загрузки: предел задан целым числом мегабайт.
pub fn too_big(limit: usize) -> String {
    format!("Файл больше {} МБ", limit / (1024 * 1024))
}

/// Длина случайного имени файла на диске.
const NAME_LEN: usize = 32;

/// Разрешённые типы: картинки, pdf, office, zip, txt, rtf.
pub fn allowed_mime(mime: &str) -> bool {
    let mime = mime.trim().to_ascii_lowercase();
    // Параметры вида «text/plain; charset=utf-8» не мешают сравнению.
    let base = mime.split(';').next().unwrap_or("").trim();
    base.starts_with("image/")
        || matches!(
            base,
            "application/pdf"
                | "application/msword"
                | "application/vnd.openxmlformats-officedocument.wordprocessingml.document"
                | "application/vnd.ms-excel"
                | "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet"
                | "application/vnd.ms-powerpoint"
                | "application/vnd.openxmlformats-officedocument.presentationml.presentation"
                | "application/zip"
                | "application/x-zip-compressed"
                | "text/plain"
                | "application/rtf"
                | "text/rtf"
        )
}

pub fn allowed_lesson_mime(mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    allowed_mime(&base)
        || base.starts_with("video/")
        || base.starts_with("audio/")
        || base == "application/octet-stream"
}

/// Сохранённый файл: случайное имя на диске и размер.
#[derive(Debug)]
pub struct Stored {
    pub name: String,
    pub size: u64,
    cleanup: Option<PathBuf>,
}

impl Stored {
    /// Оставляет файл на диске после записи ссылки в базу.
    pub fn keep(&mut self) {
        self.cleanup = None;
    }
}

impl Drop for Stored {
    fn drop(&mut self) {
        if let Some(path) = self.cleanup.take()
            && let Err(err) = std::fs::remove_file(&path)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("Не удалось удалить незавершённую загрузку: {err}");
        }
    }
}

/// Кладёт файл в `dir` под случайным именем. Папка создаётся при необходимости.
/// Расширение не нужно: тип хранится в базе и выдаётся при отдаче файла.
pub async fn save(dir: &Path, bytes: &[u8]) -> Result<Stored> {
    if bytes.len() > MAX_SIZE {
        bail!(TOO_BIG);
    }
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("не удалось создать папку загрузок {}", dir.display()))?;
    let name = Alphanumeric.sample_string(&mut rand::rng(), NAME_LEN);
    tokio::fs::write(dir.join(&name), bytes)
        .await
        .with_context(|| format!("не удалось сохранить файл {}", dir.display()))?;
    Ok(Stored {
        name,
        size: bytes.len() as u64,
        cleanup: None,
    })
}

/// Потоково кладёт поле multipart в `dir` под случайным именем, считая байты.
/// Превышение `limit` обрывает запись и удаляет недописанный файл: внутренний
/// `Err` — отказ с пределом, внешний — сбой диска. Память держит один кусок.
pub async fn save_stream(
    dir: &Path,
    limit: usize,
    mut field: Field<'_>,
) -> Result<Result<Stored, String>> {
    tokio::fs::create_dir_all(dir)
        .await
        .with_context(|| format!("не удалось создать папку загрузок {}", dir.display()))?;
    let name = Alphanumeric.sample_string(&mut rand::rng(), NAME_LEN);
    let path = dir.join(&name);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| format!("не удалось сохранить файл {}", dir.display()))?;
    let mut stored = Stored {
        name,
        size: 0,
        cleanup: Some(path),
    };
    let mut file = tokio::fs::File::from_std(file);
    loop {
        let chunk = match field.chunk().await {
            Ok(Some(chunk)) => chunk,
            Ok(None) => break,
            Err(err) if err.status() == axum::http::StatusCode::PAYLOAD_TOO_LARGE => {
                return Ok(Err(too_big(limit)));
            }
            Err(_) => return Ok(Err("Неверный запрос".into())),
        };
        stored.size += chunk.len() as u64;
        if stored.size > limit as u64 {
            return Ok(Err(too_big(limit)));
        }
        file.write_all(&chunk)
            .await
            .context("не удалось сохранить файл загрузки")?;
    }
    file.flush()
        .await
        .context("не удалось сохранить файл загрузки")?;
    Ok(Ok(stored))
}

/// Путь файла на диске. Имя приходит из базы, не от пользователя.
pub fn path(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

/// Удаляет файл с диска; отсутствие файла не ошибка (могли удалить раньше).
pub async fn remove(dir: &Path, name: &str) -> Result<()> {
    match tokio::fs::remove_file(dir.join(name)).await {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).context("не удалось удалить файл загрузки"),
    }
}

/// Заголовок Content-Disposition с исходным именем файла (в том числе кириллицей).
pub fn content_disposition(filename: &str) -> String {
    let mut encoded = String::new();
    for byte in filename.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(*byte as char);
            }
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("attachment; filename*=UTF-8''{encoded}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mime_whitelist() {
        for good in [
            "image/png",
            "image/jpeg",
            "IMAGE/GIF",
            "application/pdf",
            "application/msword",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
            "application/vnd.ms-excel",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
            "application/vnd.ms-powerpoint",
            "application/vnd.openxmlformats-officedocument.presentationml.presentation",
            "application/zip",
            "text/plain",
            "text/plain; charset=utf-8",
            "application/rtf",
        ] {
            assert!(allowed_mime(good), "{good}");
        }
        for bad in [
            "",
            "application/octet-stream",
            "application/x-msdownload",
            "text/html",
            "video/mp4",
            "application/javascript",
        ] {
            assert!(!allowed_mime(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn save_and_remove() {
        let dir = std::env::temp_dir().join(format!("bot-test-storage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let stored = save(&dir, "привет".as_bytes()).await.unwrap();
        assert_eq!(stored.size, 12);
        assert_eq!(stored.name.len(), NAME_LEN);
        assert_eq!(
            std::fs::read(path(&dir, &stored.name)).unwrap(),
            "привет".as_bytes()
        );
        // Имена случайные: два файла не совпадают.
        let other = save(&dir, "ещё".as_bytes()).await.unwrap();
        assert_ne!(stored.name, other.name);
        remove(&dir, &stored.name).await.unwrap();
        assert!(!path(&dir, &stored.name).exists());
        // Повторное удаление не ошибка.
        remove(&dir, &stored.name).await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn size_cap() {
        let dir = std::env::temp_dir().join(format!("bot-test-storage-cap-{}", std::process::id()));
        let big = vec![0u8; MAX_SIZE + 1];
        let err = save(&dir, &big).await.unwrap_err();
        assert_eq!(err.to_string(), TOO_BIG);
        assert!(!dir.exists());
    }

    /// Первое поле multipart с файлом `bytes`.
    async fn file_field(bytes: &[u8]) -> axum::extract::Multipart {
        use axum::{
            body::Body,
            extract::FromRequest,
            http::{Request, header},
        };
        let boundary = "----bot-test-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"a.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let request = Request::builder()
            .method("POST")
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(body))
            .unwrap();
        axum::extract::Multipart::from_request(request, &())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn stream_saves_bytes_and_size() {
        let dir =
            std::env::temp_dir().join(format!("bot-test-storage-stream-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut multipart = file_field("привет".as_bytes()).await;
        let field = multipart.next_field().await.unwrap().unwrap();
        let stored = save_stream(&dir, 1024, field).await.unwrap().unwrap();
        assert_eq!(stored.size, 12);
        assert_eq!(stored.name.len(), NAME_LEN);
        assert_eq!(
            std::fs::read(path(&dir, &stored.name)).unwrap(),
            "привет".as_bytes()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn stream_cap_removes_partial_file() {
        let dir = std::env::temp_dir().join(format!(
            "bot-test-storage-stream-cap-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cap = 1024 * 1024;
        let mut multipart = file_field(&vec![0u8; cap + 1]).await;
        let field = multipart.next_field().await.unwrap().unwrap();
        let err = save_stream(&dir, cap, field).await.unwrap().unwrap_err();
        assert_eq!(err, too_big(cap));
        let mut entries = tokio::fs::read_dir(&dir).await.unwrap();
        assert!(entries.next_entry().await.unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disposition_encodes_cyrillic() {
        assert_eq!(
            content_disposition("ответ.pdf"),
            "attachment; filename*=UTF-8''%D0%BE%D1%82%D0%B2%D0%B5%D1%82.pdf"
        );
        assert_eq!(
            content_disposition("my file (1).txt"),
            "attachment; filename*=UTF-8''my%20file%20%281%29.txt"
        );
    }
}
