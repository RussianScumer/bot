//! Дисковое хранилище загруженных файлов: случайные имена, лимит размера,
//! проверка типа. Один модуль на ответы тестов и материалы/ДЗ из браузера
//! (TESTS_PLAN.md и WEB_BROWSER_PLAN.md): кто внедряется первым, тот и строит.

use anyhow::{Context, Result, bail};
use rand::distr::{Alphanumeric, SampleString};
use std::path::{Path, PathBuf};

/// Предел размера файла, как у Bot API.
pub const MAX_SIZE: usize = 20 * 1024 * 1024;
pub const TOO_BIG: &str = "Файл больше 20 МБ";
pub const BAD_TYPE: &str = "Такой тип файла не поддерживается";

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

/// Сохранённый файл: случайное имя на диске и размер.
#[derive(Debug)]
pub struct Stored {
    pub name: String,
    pub size: u64,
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
    })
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