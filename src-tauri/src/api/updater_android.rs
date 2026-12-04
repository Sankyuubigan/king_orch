//! Обновление приложения на Android: проверка latest.json + установка APK.
//!
//! ## Почему это отдельный модуль, а не `api/updater.rs`
//!
//! Desktop-путь (`updater.rs`) устанавливает NSIS-инсталлер через
//! `plugin_about_updates::installer::run_install` — на Android такой механики
//! не существует структурно (нет NSIS, нет exe-инсталлера). Поэтому модуль
//! под `cfg(mobile)`, а desktop-модуль — под `cfg(not(mobile))`.
//!
//! ## Что переиспользуется, а не переписывается (§0.7)
//!
//! Проверка обновления — НЕ новый код: `about_updates_core::check_for_update`
//! (цепочка Primary latest.json → Fallback api.github.com → Graceful Empty,
//! честный Err при мёртвом единственном канале). Ядро не тянет Tauri и
//! Android-совместимо (reqwest/rustls, minisign-verify pure, downloader-core).
//! Отличие Android-пути ровно одно: ключ платформы `android-aarch64`
//! (`latest::platform_key`, SSOT ядра).
//!
//! Установка — тоже существующая механика: файл кладётся в кэш приложения и
//! отдаётся системе через тот же custom-file-provider, что и «Поделиться
//! логами» (`plugin-log-collector/src/commands.rs`). ACTION_VIEW на
//! `application/vnd.android.package-archive` открывает системный установщик.
//!
//! ## Подпись
//!
//! APK подписан тем же ключом, что установленная копия (иначе Android откажет
//! `INSTALL_FAILED_UPDATE_INCOMPATIBLE`). Проверку подписи делает сама ОС при
//! установке — второй контур (minisign) для APK был бы мёртвым кодом, поэтому
//! поле `signature` в android-записи latest.json пустое.

use serde::Serialize;
use tauri::AppHandle;

/// Найденное Android-обновление (контракт для UI панели «О приложении»).
#[derive(Serialize)]
pub struct AndroidUpdateInfo {
    pub version: String,
    pub url: String,
    pub notes: String,
}

/// MIME APK: по нему система выбирает установщик пакетов для ACTION_VIEW.
const APK_MIME: &str = "application/vnd.android.package-archive";

/// Настройки канала обновлений из `tauri.conf.json` хоста — единственный
/// источник правды (не дублируем репозиторий константой в коде).
///
/// `plugins.about-updates.repo` — Fallback-канал;
/// `plugins.updater.endpoints[0]` — Primary (latest.json).
fn update_config(app: &AppHandle) -> Result<about_updates_core::UpdateConfig, String> {
    let plugins = &app.config().plugins.0;
    let repo = plugins
        .get("about-updates")
        .and_then(|v| v.get("repo"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let latest_json_url = plugins
        .get("updater")
        .and_then(|v| v.get("endpoints"))
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let pubkey = plugins
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());

    if repo.is_empty() && latest_json_url.is_none() {
        // Ни одного канала — проверять нечем. Это ошибка конфигурации, а не
        // «обновлений нет»: молчаливое Ok(None) скрыло бы поломку от юзера.
        return Err(
            "в tauri.conf.json не настроен канал обновлений (plugins.about-updates.repo / \
             plugins.updater.endpoints)"
                .to_string(),
        );
    }

    Ok(about_updates_core::UpdateConfig {
        repo,
        latest_json_url,
        pubkey,
    })
}

/// Проверить наличие обновления для Android.
///
/// `Ok(None)` — версия актуальна. Сетевые ошибки и битый latest.json при
/// отсутствии фолбэка — `Err` (ложное «актуально» запрещено).
#[tauri::command]
pub async fn android_check_update(
    app: AppHandle,
) -> Result<Option<AndroidUpdateInfo>, String> {
    let cfg = update_config(&app)?;
    let current = app.package_info().version.to_string();
    log::info!("[updater-android] проверка обновлений, текущая версия {}", current);

    let found = about_updates_core::check_for_update(&cfg, &current).await?;
    match found {
        Some(c) => {
            log::info!(
                "[updater-android] доступно обновление {} (канал {})",
                c.version,
                c.source
            );
            Ok(Some(AndroidUpdateInfo {
                version: c.version,
                url: c.download_url,
                notes: c.notes.unwrap_or_default(),
            }))
        }
        None => {
            log::info!("[updater-android] обновлений нет");
            Ok(None)
        }
    }
}

/// Скачать APK и открыть системный установщик.
///
/// Возвращает человекочитаемое имя файла. Установку выполняет система:
/// приложение только отдаёт ей подписанный APK через content:// URI.
#[tauri::command]
pub async fn android_install_update(
    app: AppHandle,
    url: String,
    version: String,
) -> Result<String, String> {
    log::info!("[updater-android] установка {} из {}", version, url);
    install_impl(&app, &url, &version).await
}

#[cfg(target_os = "android")]
async fn install_impl(app: &AppHandle, url: &str, version: &str) -> Result<String, String> {
    use tauri::Manager;
    use tauri_plugin_android_fs::{AndroidFsExt, CustomFile};

    let cache_dir = app
        .path()
        .app_cache_dir()
        .map_err(|e| format!("не удалось получить каталог кэша: {e}"))?
        .join("apk_update");
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("не удалось создать каталог для APK: {e}"))?;

    // Имя — из URL ассета (он версионный по контракту latest.json), с
    // фолбэком на версию: расширение .apk обязательно, иначе установщик
    // системы не распознает пакет.
    let mut name = url
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("update.apk")
        .to_string();
    if !name.to_lowercase().ends_with(".apk") {
        name = format!("king_orch_{version}.apk");
    }
    let path = cache_dir.join(&name);
    // Старый файл того же имени удаляем: downloader видит min_size и может
    // решить «уже скачано» — но это прошлая версия, а не текущая загрузка.
    if path.exists() {
        let _ = std::fs::remove_file(&path);
    }

    plugin_downloader::download(
        url,
        &path,
        plugin_downloader::DownloadOptions {
            label: format!("Обновление {version}"),
            kind: "app".to_string(),
            // APK меньше 1 МБ — точно не пакет (HTML-страница-заглушка/ошибка).
            min_size: Some(1024 * 1024),
            ..Default::default()
        },
        None,
    )
    .await?;

    let len = std::fs::metadata(&path)
        .map(|m| m.len())
        .map_err(|e| format!("не удалось прочитать размер APK: {e}"))?;

    let fs = app.android_fs_async();
    let open_path = path.clone();
    let uri = fs
        .register_simple_readonly_custom_file(
            name.clone(),
            Some(APK_MIME.to_string()),
            Some(len),
            None,
            move || std::fs::File::open(&open_path).map(CustomFile::from_file),
        )
        .map_err(|e| format!("не удалось подготовить APK к установке: {e}"))?;

    fs.opener().open_file(&uri).await.map_err(|e| {
        // Установщик не открылся — освобождаем регистрацию провайдера, чтобы
        // повторная попытка не копила висячие URI.
        let _ = fs.unregister_simple_custom_file(&uri);
        format!("не удалось открыть системный установщик: {e}")
    })?;

    log::info!("[updater-android] системный установщик открыт для {name}");
    Ok(name)
}

#[cfg(not(target_os = "android"))]
async fn install_impl(_app: &AppHandle, _url: &str, _version: &str) -> Result<String, String> {
    // Модуль регистрируется только в mobile-сборке; на прочих платформах
    // установка APK не существует — честный отказ, а не тихий no-op.
    Err("установка APK доступна только на Android".to_string())
}
