use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};

const DENO_URL: &str = "https://github.com/denoland/deno/releases/download/v2.9.5/deno-x86_64-pc-windows-msvc.zip";
const CHROME_JSON_URL: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
pub fn get_bins_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("bins")
}

fn bin_filename(name: &str) -> String {
    if cfg!(target_os = "windows") {
        format!("{}.exe", name)
    } else {
        name.to_string()
    }
}

fn bin_url(name: &str) -> Result<&'static str, String> {
    match name {
        "deno" => Ok(DENO_URL),
        // yt-dlp НЕ здесь: бинарь управляется плагином plugin-ytdlp-wrapper
        // (<exe>/ytdlp, установка/обновление с GitHub) — см. infra/tools/youtube.rs.
        _ => Err(format!("Неизвестный бинарник: {}", name)),
    }
}

fn is_zip(name: &str) -> bool {
    name == "deno"
}

/// Скачивание байтов единым движком plugin-downloader (temp-файл → память).
fn download_bytes_with_fallback(url: &str, log_cb: &dyn Fn(String)) -> Result<Vec<u8>, String> {
    let opts = plugin_downloader::DownloadOptions {
        label: "Загрузка бинаря".into(),
        kind: "bin".into(),
        ..Default::default()
    };
    let bytes = plugin_downloader::download_bytes_blocking(url, opts)?;
    log_cb(format!("📥 Скачано {} МБ", bytes.len() as f64 / 1024.0 / 1024.0));
    Ok(bytes)
}

/// Скачивание файла единым движком plugin-downloader.
/// `log_cb` должен быть `Send + Sync` — требование async-callback'ов движка.
fn download_file_sync(
    url: &str,
    dest: &Path,
    log_cb: &(dyn Fn(String) + Send + Sync),
) -> Result<(), String> {
    log_cb(format!("📥 Скачивание {}...", url));
    let opts = plugin_downloader::DownloadOptions {
        label: dest
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "Бинарь".into()),
        kind: "bin".into(),
        ..Default::default()
    };
    plugin_downloader::download_blocking(url, dest, opts, Some(log_cb))?;
    log_cb(format!(
        "📥 Скачано {} МБ",
        fs::metadata(dest).map(|m| m.len()).unwrap_or(0) as f64 / 1024.0 / 1024.0
    ));
    Ok(())
}

fn extract_zip_entry(zip_bytes: &[u8], bins_dir: &Path, target_exe: &str, log_cb: &dyn Fn(String)) -> Result<(), String> {
    log_cb("📦 Распаковка zip...".to_string());

    let reader = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| format!("Ошибка открытия zip: {}", e))?;

    let dest = bins_dir.join(target_exe);

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)
            .map_err(|e| format!("Ошибка чтения zip-записи: {}", e))?;

        let entry_name = entry.name().to_string();
        let entry_lower = entry_name.to_lowercase();
        let target_lower = target_exe.to_lowercase();

        if entry_lower == target_lower || entry_lower.ends_with(&target_lower) {
            let mut out = fs::File::create(&dest)
                .map_err(|e| format!("Ошибка создания {}: {}", dest.display(), e))?;
            std::io::copy(&mut entry, &mut out)
                .map_err(|e| format!("Ошибка распаковки: {}", e))?;
            log_cb(format!("✅ Распакован {}", entry_name));
            return Ok(());
        }
    }

    Err(format!("{} не найден внутри zip-архива", target_exe))
}

/// Распаковка ВСЕХ записей zip (для Chrome-for-Testing — многофайловый архив).
fn extract_zip_all(zip_bytes: &[u8], dest_dir: &Path, log_cb: &dyn Fn(String)) -> Result<(), String> {
    log_cb("📦 Распаковка архива...".to_string());
    fs::create_dir_all(dest_dir).map_err(|e| format!("Ошибка создания {}: {}", dest_dir.display(), e))?;

    let reader = Cursor::new(zip_bytes);
    let mut archive = zip::ZipArchive::new(reader)
        .map_err(|e| format!("Ошибка открытия zip: {}", e))?;

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i)
            .map_err(|e| format!("Ошибка чтения zip-записи: {}", e))?;

        let entry_name = entry.name().replace('\\', "/");

        if entry_name.ends_with('/') {
            fs::create_dir_all(dest_dir.join(&entry_name)).ok();
            continue;
        }

        // защита от zip-slip
        if entry_name.starts_with('/') || entry_name.split('/').any(|p| p == "..") {
            return Err(format!("Недопустимый путь в архиве: {}", entry_name));
        }

        let out_path = dest_dir.join(&entry_name);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Ошибка создания {}: {}", parent.display(), e))?;
        }
        let mut out = fs::File::create(&out_path)
            .map_err(|e| format!("Ошибка создания {}: {}", out_path.display(), e))?;
        std::io::copy(&mut entry, &mut out)
            .map_err(|e| format!("Ошибка распаковки {}: {}", entry_name, e))?;
    }

    log_cb(format!("✅ Распаковано {} записей", archive.len()));
    Ok(())
}

fn find_chrome_exe(dir: &Path) -> Option<PathBuf> {
    let mut stack: Vec<PathBuf> = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = fs::read_dir(&d).ok()?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().map(|n| n.to_string_lossy().to_lowercase()) == Some("chrome.exe".to_string()) {
                return Some(p);
            }
        }
    }
    None
}

/// Авто-докачка Chrome-for-Testing (стабильный канал, win64) в bins/chrome/.
/// Возвращает путь к chrome.exe.
pub fn ensure_chrome_bin<L: Fn(String) + Send + Sync>(bins_dir: &Path, log_cb: &L) -> Result<PathBuf, String> {
    let chrome_dir = bins_dir.join("chrome");
    if let Some(exe) = find_chrome_exe(&chrome_dir) {
        return Ok(exe);
    }

    fs::create_dir_all(&chrome_dir).map_err(|e| format!("Ошибка создания {}: {}", chrome_dir.display(), e))?;
    log_cb("🔄 Первый запуск браузера: скачиваем Chrome-for-Testing (~150 МБ)...".to_string());

    // 1. Актуальная стабильная версия и URL win64-сборки
    let json = reqwest::blocking::get(CHROME_JSON_URL)
        .map_err(|e| format!("Ошибка запроса {}: {}", CHROME_JSON_URL, e))?
        .text()
        .map_err(|e| format!("Ошибка чтения JSON: {}", e))?;

    let root: serde_json::Value = serde_json::from_str(&json)
        .map_err(|e| format!("Ошибка парсинга JSON: {}", e))?;

    let stable = &root["channels"]["Stable"];
    let version = stable["version"].as_str().unwrap_or("?").to_string();
    let mut win64_url: Option<String> = None;
    if let Some(downloads) = stable["downloads"]["chrome"].as_array() {
        for d in downloads {
            if d["platform"].as_str() == Some("win64") {
                if let Some(u) = d["url"].as_str() {
                    win64_url = Some(u.to_string());
                }
            }
        }
    }
    let url = win64_url.ok_or_else(|| format!("Нет win64-сборки Chrome for Testing (v{})", version))?;

    // 2. Скачивание (большой файл — длинный таймаут, с фоллбэком)
    log_cb(format!("📥 Chrome-for-Testing v{} — скачивание...", version));
    let bytes = download_bytes_with_fallback(&url, log_cb)?;
    log_cb(format!("📥 Скачано {} МБ", bytes.len() as f64 / 1024.0 / 1024.0));

    let zip_path = chrome_dir.join("chrome-for-testing.zip");
    fs::write(&zip_path, &bytes).map_err(|e| format!("Ошибка записи {}: {}", zip_path.display(), e))?;

    // 3. Распаковка целиком
    extract_zip_all(&bytes, &chrome_dir, log_cb)?;
    fs::remove_file(&zip_path).ok();

    let exe = find_chrome_exe(&chrome_dir)
        .ok_or_else(|| "chrome.exe не найден после распаковки".to_string())?;
    log_cb(format!("✅ Chrome-for-Testing v{} установлен", version));

    Ok(exe)
}

pub fn ensure_runtime_bin(
    name: &str,
    bins_dir: &Path,
    log_cb: impl Fn(String) + Send + Sync,
) -> Result<PathBuf, String> {
    // Android: дочерние бинарники из data-каталога приложения не запускаются
    // (W^X, API 29+; targetSdk проекта = 36), а сборок Deno под Android не
    // публикуется вовсе. Скачивать нечего и некуда — честный отказ ДО любой
    // сетевой активности: раньше телефон тянул ~50 МБ Windows-архива и падал.
    if std::env::consts::OS == "android" {
        return Err(format!(
            "{} не поддерживается на Android: сборок Deno для Android не существует, \
             а запуск дочерних бинарников из каталога приложения запрещён платформой",
            name
        ));
    }
    let bins_dir = bins_dir.to_path_buf();
    let bin_name = bin_filename(name);
    let bin_path = bins_dir.join(&bin_name);

    if bin_path.exists() {
        return Ok(bin_path);
    }

    fs::create_dir_all(&bins_dir)
        .map_err(|e| format!("Ошибка создания {}: {}", bins_dir.display(), e))?;

    let url = bin_url(name)?;

    log_cb(format!("🔄 Первый запуск: скачиваем {}... Это займёт около минуты", name));

    if is_zip(name) {
        let bytes = download_bytes_with_fallback(url, &log_cb)?;
        log_cb(format!("📥 Скачано {} МБ, распаковка...", bytes.len() as f64 / 1024.0 / 1024.0));
        extract_zip_entry(&bytes, &bins_dir, &bin_name, &log_cb)?;
    } else {
        download_file_sync(url, &bin_path, &log_cb)?;
    }

    #[cfg(not(target_os = "windows"))]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&bin_path, fs::Permissions::from_mode(0o755)).ok();
    }

    log_cb(format!("✅ {} установлен", name));

    Ok(bin_path)
}
