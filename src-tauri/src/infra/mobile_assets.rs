//! M2 (PRP Android-gateway): материализация bundled-ресурсов из APK в песочницу.
//!
//! Tauri кладёт `resources` из `tauri.conf.json` в `assets/` APK. На файловой
//! системе этих файлов нет, поэтому `config.rs::bundled_resource` не может их
//! найти через обычный `PathBuf`. Единственный легальный источник —
//! `AppHandle::asset_resolver()`. При первом запуске (или смене версии)
//! выкладываем всё в `<data_dir>/bundled/<version>/` и ставим маркер.
//! Отказ — громкий `Err`, а не тишиной (§0.7 AGENTS.md).

use std::fs;
use std::io::Write;
use std::path::Path;
use tauri::AppHandle;

/// Префикс ассетов в APK (совпадает с ключом `resources` в tauri.conf.json).
const ASSET_PREFIX: &str = "agents/";
/// Имя маркера версии материализованных ресурсов.
const MARKER: &str = ".bundled-version";

/// Материализовать bundled-ресурсы из APK в песочницу приложения.
///
/// Возвращает количество выписанных файлов. Повторный вызов с тем же маркером
/// версии — no-op (агенты не перезаписываются при каждом старте).
pub fn materialize(app: &AppHandle) -> Result<usize, String> {
    let base = crate::infra::paths::bundled_data_dir()
        .ok_or_else(|| "mobile_assets: раскладка не дала bundled_data_dir".to_string())?;
    let marker = base.join(MARKER);
    let version = env!("CARGO_PKG_VERSION");
    if marker.is_file() {
        if let Ok(v) = fs::read_to_string(&marker) {
            if v.trim() == version {
                log::info!("[mobile-assets] ресурсы версии {} уже материализованы", version);
                return Ok(0);
            }
        }
    }

    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    for (key, bytes) in app.asset_resolver().iter() {
        if let Some(rel) = key.strip_prefix(ASSET_PREFIX) {
            if rel.is_empty() {
                continue;
            }
            write_file(&base.join("agents").join(rel), &bytes)?;
            count += 1;
        } else if key.as_ref() == "sampling_presets.json" {
            write_file(&base.join("sampling_presets.json"), &bytes)?;
            count += 1;
        }
    }
    if count == 0 {
        return Err(format!(
            "mobile_assets: в APK не найдено ни одного ассета '{}' — агенты недоступны",
            ASSET_PREFIX
        ));
    }

    let mut f = fs::File::create(&marker).map_err(|e| e.to_string())?;
    f.write_all(version.as_bytes()).map_err(|e| e.to_string())?;
    log::info!(
        "[mobile-assets] материализовано {} файлов из APK в {}",
        count,
        base.display()
    );
    Ok(count)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {}", parent.display(), e))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {}", path.display(), e))
}
