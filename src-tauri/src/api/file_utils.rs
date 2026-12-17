use std::fs;
use std::path::Path;

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct AttachmentMetadata {
    pub file_name: String,
    pub mime_type: String,
    pub file_path: String,
    pub is_dir: bool,
    pub size: u64,
}

/// Записать байты по пути из системного диалога (`saveDialog`).
///
/// Android отдаёт из `ACTION_CREATE_DOCUMENT` не путь, а `content://` URI:
/// `std::fs::write` на нём падает с `No directory (os error 2)` (доказано на
/// устройстве 02.12.2026, экспорт профиля). SAF-запись идёт через
/// `tauri-plugin-android-fs` (`write` полностью заменяет содержимое), десктоп
/// остаётся на `std::fs::write`.
///
/// # Safety
/// Блокирующий SAF-API вызывается из `spawn_blocking`, чтобы не голодить
/// tokio-воркеры на файлах в сотни МБ.
pub(crate) async fn write_user_file(
    app: &tauri::AppHandle,
    path: &str,
    bytes: &[u8],
) -> Result<(), String> {
    #[cfg(mobile)]
    {
        let app = app.clone();
        let uri = path.to_string();
        let payload = bytes.to_vec();
        tauri::async_runtime::spawn_blocking(move || {
            use tauri_plugin_android_fs::{AndroidFsExt, FsUri};
            app.android_fs()
                .write(&FsUri::from_uri(uri), &payload)
                .map_err(|e| format!("Ошибка записи файла: {}", e))
        })
        .await
        .map_err(|e| format!("Запись файла прервана: {}", e))?
    }
    #[cfg(not(mobile))]
    {
        let _ = app;
        fs::write(path, bytes).map_err(|e| format!("Ошибка записи файла: {}", e))
    }
}

#[tauri::command]
pub fn write_text_file(path: String, content: String) -> Result<(), String> {
    fs::write(&path, content).map_err(|e| format!("Ошибка записи файла: {}", e))?;
    Ok(())
}

#[tauri::command]
pub fn read_text_file(path: String) -> Result<String, String> {
    fs::read_to_string(&path).map_err(|e| format!("Ошибка чтения файла: {}", e))
}

/// Метаданные вложений для чата. На Android пути из системного пикера — это
/// `content://` URI (SAF), std::fs их не читает: URI материализуются копией в
/// `cache_dir/imports/<session>/` (PRP 261128_0153 C6, плагин
/// tauri-plugin-android-fs), дальше чат работает с обычными файлами.
/// GGUF через SAF не ходит — модели качает downloader напрямую в engines_dir.
#[tauri::command]
pub async fn get_attachment_metadata(
    app: tauri::AppHandle,
    session_id: String,
    paths: Vec<String>,
) -> Result<Vec<AttachmentMetadata>, String> {
    #[cfg(mobile)]
    {
        // android_fs() — блокирующий SAF-API: выносим в пул блокирующих задач,
        // чтобы чтение десятков МБ не голодало tokio-воркеры.
        return tauri::async_runtime::spawn_blocking(move || {
            materialize_and_describe(&app, &session_id, paths)
        })
        .await
        .map_err(|e| format!("Материализация вложений прервана: {}", e))?;
    }
    #[cfg(not(mobile))]
    {
        let _ = (&app, &session_id);
        return describe_local_paths(paths);
    }
}

/// Десктоп: пути из диалога/драг-дропа — обычные файловые пути.
#[cfg(not(mobile))]
fn describe_local_paths(paths: Vec<String>) -> Result<Vec<AttachmentMetadata>, String> {
    paths
        .into_iter()
        .map(|path| {
            let file_path = Path::new(&path);
            let metadata = fs::metadata(file_path).map_err(|error| {
                log::error!("Не удалось проверить путь {:?}: {}", path, error);
                format!("Путь недоступен: {}", path)
            })?;
            let file_name = file_path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| !name.is_empty())
                .ok_or_else(|| format!("Не удалось определить имя: {}", path))?
                .to_string();
            let is_dir = metadata.is_dir();
            let mime_type = if is_dir {
                "application/x-directory".to_string()
            } else {
                mime_from_path(file_path)
            };
            Ok(AttachmentMetadata {
                file_name,
                mime_type,
                file_path: path,
                is_dir,
                size: metadata.len(),
            })
        })
        .collect()
}

/// Android (C6): `content://` URI → копия в `cache_dir/imports/<session>/<idx>_<имя>`
/// → метаданные уже материализованного файла. Папки SAF для вложений не
/// поддерживаются — честный отказ вместо имитации is_dir.
#[cfg(mobile)]
fn materialize_and_describe(
    app: &tauri::AppHandle,
    session_id: &str,
    paths: Vec<String>,
) -> Result<Vec<AttachmentMetadata>, String> {
    use tauri::Manager;
    use tauri_plugin_android_fs::{AndroidFsExt, FsUri};

    let cache = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("Каталог кэша недоступен: {}", e))?;
    let imports = cache
        .join("imports")
        .join(import_session_dir(session_id));
    fs::create_dir_all(&imports)
        .map_err(|e| format!("Не удалось создать каталог импорта: {}", e))?;

    let fs = app.android_fs();
    let mut out = Vec::with_capacity(paths.len());
    for (idx, raw) in paths.into_iter().enumerate() {
        let uri = FsUri::from_uri(raw);
        let entry_type = fs
            .get_type(&uri)
            .map_err(|e| format!("Файл из пикера недоступен: {}", e))?;
        let name = sanitize_import_name(&fs.get_name_or_last_path_segment(&uri));
        match entry_type {
            tauri_plugin_android_fs::EntryType::File { mime_type } => {
                let mime = if mime_type.is_empty() {
                    mime_from_path(Path::new(&name))
                } else {
                    mime_type
                };
                let bytes = fs
                    .read(&uri)
                    .map_err(|e| format!("Не удалось прочитать «{}»: {}", name, e))?;
                let dest = imports.join(format!("{}_{}", idx, name));
                fs::write(&dest, &bytes)
                    .map_err(|e| format!("Не удалось сохранить «{}»: {}", name, e))?;
                log::info!(
                    "[вложения] SAF URI материализован: {} → {} ({} байт)",
                    name,
                    dest.display(),
                    bytes.len()
                );
                let size = bytes.len() as u64;
                out.push(AttachmentMetadata {
                    file_name: name,
                    mime_type: mime,
                    file_path: dest.to_string_lossy().into_owned(),
                    is_dir: false,
                    size,
                });
            }
            tauri_plugin_android_fs::EntryType::Dir => {
                return Err(
                    "Выбор папок на Android не поддерживается — прикрепляйте файлы".to_string(),
                );
            }
        }
    }
    Ok(out)
}

/// Имя материализованного файла: разделители путей и запрещённые файловой
/// системой символы → '_', пустое → «file».
#[cfg(any(mobile, test))] // используется mobile-сборкой и тестами; в desktop-прод не компилируется
fn sanitize_import_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return "file".to_string();
    }
    trimmed.chars().take(120).collect()
}

/// Каталог сессии внутри `imports/`: только [a-z0-9_-] (остальное → '_'),
/// пустое → «anon». '/' и '\' исчезают — path traversal невозможен.
#[cfg(any(mobile, test))] // используется mobile-сборкой и тестами; в desktop-прод не компилируется
fn import_session_dir(session_id: &str) -> String {
    let cleaned: String = session_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "anon".to_string()
    } else {
        cleaned
    }
}

#[cfg(test)]
mod attachment_import_tests {
    use super::*;

    /// Каталог сессии безопасен: только [a-z0-9_-], пустое → «anon».
    #[test]
    fn import_session_dir_sands_and_defaults() {
        assert_eq!(import_session_dir("1794163621028"), "1794163621028");
        assert_eq!(import_session_dir(""), "anon");
        assert_eq!(import_session_dir("   "), "anon");
        // Слэши/точки → '_': traversal из imports/ невозможен.
        assert_eq!(import_session_dir("../evil"), "___evil");
        assert_eq!(import_session_dir("a/b\\c"), "a_b_c");
    }

    /// Имя файла материализации: запрещённые символы → '_', пустое → «file».
    #[test]
    fn sanitize_import_name_replaces_and_defaults() {
        assert_eq!(sanitize_import_name("report.txt"), "report.txt");
        assert_eq!(sanitize_import_name("a/b:c"), "a_b_c");
        assert_eq!(sanitize_import_name("   "), "file");
        assert_eq!(sanitize_import_name(""), "file");
        let long = "x".repeat(500);
        assert_eq!(sanitize_import_name(&long).chars().count(), 120);
    }
}

#[tauri::command]
pub fn get_image_data_url(path: String) -> Result<String, String> {
    let file_path = Path::new(&path);
    let metadata = fs::metadata(file_path).map_err(|error| {
        log::error!("Не удалось проверить изображение {:?}: {}", path, error);
        format!("Файл изображения недоступен: {}", path)
    })?;
    if metadata.is_dir() {
        return Err(format!("Путь является папкой, а не изображением: {}", path));
    }
    let mime_type = mime_from_path(file_path);
    if !mime_type.starts_with("image/") {
        return Err(format!("Файл не является поддерживаемым изображением: {}", path));
    }
    let bytes = fs::read(file_path).map_err(|error| {
        log::error!("Не удалось прочитать изображение {:?}: {}", path, error);
        format!("Не удалось прочитать изображение: {}", path)
    })?;
    if bytes.is_empty() {
        return Err(format!("Файл изображения пуст: {}", path));
    }
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{};base64,{}", mime_type, encoded))
}

/// Data-URL для видео из чата (клип сгенерирован локально, в `messages[]` он
/// лежит только по file_path — webm десятки МБ, base64 туда нельзя).
#[tauri::command]
pub fn get_video_data_url(path: String) -> Result<String, String> {
    let file_path = Path::new(&path);
    let metadata = fs::metadata(file_path).map_err(|error| {
        log::error!("Не удалось проверить видео {:?}: {}", path, error);
        format!("Файл видео недоступен: {}", path)
    })?;
    if metadata.is_dir() {
        return Err(format!("Путь является папкой, а не видео: {}", path));
    }
    let mime_type = mime_from_path(file_path);
    if !mime_type.starts_with("video/") {
        return Err(format!("Файл не является поддерживаемым видео: {}", path));
    }
    let bytes = fs::read(file_path).map_err(|error| {
        log::error!("Не удалось прочитать видео {:?}: {}", path, error);
        format!("Не удалось прочитать видео: {}", path)
    })?;
    if bytes.is_empty() {
        return Err(format!("Файл видео пуст: {}", path));
    }
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:{};base64,{}", mime_type, encoded))
}

#[tauri::command]
pub async fn save_image_from_path(
    app: tauri::AppHandle,
    source_path: String,
    destination_path: String,
) -> Result<(), String> {
    let bytes = read_artifact_bytes(&source_path)?;
    write_user_file(&app, &destination_path, &bytes).await
}

/// Прочитать файл-артефакт приложения (изображение/видео сессии).
///
/// Артефакты всегда лежат в каталогах приложения обычными файлами, поэтому
/// здесь достаточно `std::fs`; SAF-специфика — только у путей из диалога.
fn read_artifact_bytes(source_path: &str) -> Result<Vec<u8>, String> {
    let source = Path::new(source_path);
    let metadata = fs::metadata(source).map_err(|error| {
        log::error!(
            "Не удалось проверить исходное изображение {:?}: {}",
            source_path,
            error
        );
        format!("Исходное изображение недоступно: {}", source_path)
    })?;
    if metadata.is_dir() {
        return Err("Нельзя сохранить папку как изображение".to_string());
    }
    fs::read(source).map_err(|error| {
        log::error!("Не удалось прочитать изображение {:?}: {}", source_path, error);
        format!("Не удалось прочитать файл: {}", error)
    })
}

#[tauri::command]
pub fn reveal_path(path: String) -> Result<(), String> {
    crate::infra::reveal_path(&path)
}

/// Сохранить base64-картинку из чата по выбранному пути (пункт меню
/// «Сохранить изображение»). Принимает и чистый base64, и data-URL.
#[tauri::command]
pub async fn save_image_file(
    app: tauri::AppHandle,
    path: String,
    data_base64: String,
) -> Result<(), String> {
    let raw = data_base64.split_once(',').map(|(_, b)| b).unwrap_or(&data_base64);
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw.trim())
        .map_err(|e| format!("Ошибка декодирования base64: {}", e))?;
    if bytes.is_empty() {
        return Err("Пустые данные изображения".to_string());
    }
    write_user_file(&app, &path, &bytes).await
}

fn mime_from_path(path: &Path) -> String {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match extension.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "tif" | "tiff" => "image/tiff",
        "ico" => "image/x-icon",
        "wav" => "audio/wav",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" => "audio/ogg",
        "m4a" => "audio/mp4",
        "txt" => "text/plain",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "md" => "text/markdown",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
    .to_string()
}
