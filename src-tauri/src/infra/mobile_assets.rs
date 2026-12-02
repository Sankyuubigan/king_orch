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
use std::path::{Path, PathBuf};
use tauri::AppHandle;

/// Префикс ассетов агентов (совпадает с ключом `resources` в tauri.conf.json).
///
/// ВАЖНО: ключи `AssetResolver::iter` приходят в форме `AssetKey`, а
/// `AssetKey::from` (tauri-utils/src/assets.rs) ВСЕГДА добавляет ведущий `/`
/// (`Path::new(&Component::RootDir).join(path)`). Поэтому реальный ключ —
/// `/agents/...`, а не `agents/...`. Доказательство: дамп строк собранного
/// `.so` — `\0/agents/psychotherapist/backend/decomposer.md`.
/// Нормализацию делает [`classify_key`], сравнение идёт по префиксу без слэша.
const ASSET_PREFIX: &str = "agents/";
/// Имя маркера версии материализованных ресурсов.
const MARKER: &str = ".bundled-version";
/// Одиночный bundled-файл рядом с `agents/`.
const SAMPLING_PRESETS: &str = "sampling_presets.json";

/// Куда раскладывать ассет из APK.
#[derive(Debug, PartialEq, Eq)]
enum AssetTarget {
    /// Файл агентов: путь относительно `agents/`.
    Agent(String),
    /// `sampling_presets.json` в корне bundled-каталога.
    SamplingPresets,
}

/// Нормализовать ключ ассета и решить, наш ли он.
///
/// `AssetKey` всегда приходит с ведущим `/` (см. `ASSET_PREFIX`), но
/// нормализация терпима и к форме без слэша — чтобы фикс не зависел от
/// поведения Tauri, которое может измениться.
fn classify_key(raw: &str) -> Option<AssetTarget> {
    let key = raw.trim_start_matches('/');
    if let Some(rel) = key.strip_prefix(ASSET_PREFIX) {
        if rel.is_empty() {
            return None;
        }
        return Some(AssetTarget::Agent(rel.to_string()));
    }
    if key == SAMPLING_PRESETS {
        return Some(AssetTarget::SamplingPresets);
    }
    None
}

/// Материализовать bundled-ресурсы из APK в песочницу приложения.
///
/// Возвращает количество выписанных файлов. Повторный вызов с тем же маркером
/// версии — no-op (агенты не перезаписываются при каждом старте).
pub fn materialize(app: &AppHandle) -> Result<usize, String> {
    let base = crate::infra::paths::bundled_data_dir()
        .ok_or_else(|| "mobile_assets: раскладка не дала bundled_data_dir".to_string())?;
    let marker = base.join(MARKER);
    let version = env!("CARGO_PKG_VERSION");
    log::warn!(
        "[mobile-assets] Старт материализации: version={} base='{}' marker_exists={}",
        version,
        base.display(),
        marker.is_file()
    );
    if marker.is_file() {
        if let Ok(v) = fs::read_to_string(&marker) {
            if v.trim() == version {
                log::warn!(
                    "[mobile-assets] Ресурсы версии {} уже материализованы: base='{}'",
                    version,
                    base.display()
                );
                return Ok(0);
            }
            log::warn!(
                "[mobile-assets] Маркер версии изменился: was='{}' now='{}', перезаписываю base='{}'",
                v.trim(),
                version,
                base.display()
            );
        }
    }

    fs::create_dir_all(&base).map_err(|e| e.to_string())?;
    let mut count = 0usize;
    let mut agent_count = 0usize;

    // ВАЖНО (второй слой бага «агенты не работают»): `AssetResolver::iter()`
    // отдаёт СЫРЫЕ байты из `phf::Map`, а они в релизной сборке сжаты brotli
    // (`EmbeddedAssets::iter` → `Cow::Borrowed(*b)`, а распаковка живёт ТОЛЬКО
    // в `EmbeddedAssets::get`, tauri-utils/src/assets.rs). Запись `iter`-байтов
    // на диск давала файлы, которые читатель отвергал: `.yaml` падали с
    // «stream did not contain valid UTF-8», `.md` молча теряли frontmatter.
    // Поэтому: сначала собираем ключи из `iter()`, затем читаем каждый через
    // `get()`, который распаковывает.
    let resolver = app.asset_resolver();
    let keys: Vec<String> = resolver.iter().map(|(k, _)| k.to_string()).collect();
    let total_keys = keys.len();
    let mut seen_sample: Vec<String> = keys.iter().take(3).cloned().collect();
    if seen_sample.is_empty() {
        seen_sample.push("<резолвер пуст>".to_string());
    }

    for key in keys {
        let target = match classify_key(&key) {
            Some(target) => target,
            None => continue,
        };
        let Some(asset) = resolver.get(key.clone()) else {
            let err = format!(
                "mobile_assets: ключ '{}' есть в iter(), но get() его не отдал — резолвер противоречив",
                key
            );
            log::error!("[mobile-assets] {}", err);
            return Err(err);
        };
        match target {
            AssetTarget::Agent(rel) => {
                write_file(&base.join("agents").join(rel), &asset.bytes)?;
                count += 1;
                agent_count += 1;
            }
            AssetTarget::SamplingPresets => {
                write_file(&base.join(SAMPLING_PRESETS), &asset.bytes)?;
                count += 1;
            }
        }
    }
    if count == 0 {
        let err = format!(
            "mobile_assets: в APK не найдено ни одного ассета '{}' — агенты недоступны (base='{}', ключей в резолвере={}, первые={:?})",
            ASSET_PREFIX,
            base.display(),
            total_keys,
            seen_sample
        );
        log::error!("[mobile-assets] {}", err);
        return Err(err);
    }

    let mut f = fs::File::create(&marker).map_err(|e| e.to_string())?;
    f.write_all(version.as_bytes()).map_err(|e| e.to_string())?;
    log::warn!(
        "[mobile-assets] Материализовано файлов: {} (agents={}) из APK в '{}', marker='{}'",
        count,
        agent_count,
        base.display(),
        marker.display()
    );
    Ok(count)
}

fn write_file(path: &PathBuf, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {}", parent.display(), e))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {}", path.display(), e))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ГЛАВНЫЙ регресс-тест бага «пропали все агенты»: реальный ключ приходит
    /// с ведущим слэшем (доказано дампом строк `.so`). До фикса `strip_prefix`
    /// по `"agents/"` не срабатывал ни на одном файле — 275 ассетов в APK,
    /// 0 материализованных.
    #[test]
    fn classifies_key_with_leading_slash() {
        assert_eq!(
            classify_key("/agents/psychotherapist/backend/decomposer.md"),
            Some(AssetTarget::Agent(
                "psychotherapist/backend/decomposer.md".to_string()
            ))
        );
        assert_eq!(
            classify_key("/sampling_presets.json"),
            Some(AssetTarget::SamplingPresets)
        );
    }

    /// Терпимость к форме без слэша: если Tauri перестанет добавлять корень,
    /// материализация не должна молча сломаться.
    #[test]
    fn classifies_key_without_leading_slash() {
        assert_eq!(
            classify_key("agents/3d-gen/backend/mesh_helper.md"),
            Some(AssetTarget::Agent("3d-gen/backend/mesh_helper.md".to_string()))
        );
        assert_eq!(
            classify_key("sampling_presets.json"),
            Some(AssetTarget::SamplingPresets)
        );
    }

    /// Чужие ассеты (фронтенд) не должны попадать в bundled-каталог.
    #[test]
    fn ignores_frontend_assets() {
        assert_eq!(classify_key("/index.html"), None);
        assert_eq!(classify_key("/assets/index-abc123.js"), None);
        assert_eq!(classify_key("/agents"), None);
        assert_eq!(classify_key("/agents/"), None);
        assert_eq!(classify_key("/tasks_for_test_llm/x.json"), None);
    }

    /// `Path` нужен только для сигнатуры `write_file`; тест-страж на то,
    /// что относительный путь агента не «съедает» вложенность.
    #[test]
    fn agent_relative_path_keeps_subdirs() {
        match classify_key("/agents/a/b/c.md") {
            Some(AssetTarget::Agent(rel)) => {
                assert_eq!(rel, "a/b/c.md");
                assert!(!Path::new(&rel).is_absolute());
            }
            other => panic!("ожидался Agent, получено {:?}", other),
        }
    }
}
