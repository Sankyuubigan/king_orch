//! Дверь модуля каталога медиа-вложений: общие типы (`RequestMedia`,
//! кандидаты, локаторы), SSOT-цепочка активного бандла и реэкспорты подмодулей.
//!
//! Раскладка (декомпозиция god-файла 17.12.2026 — ЧИСТЫЙ перенос кода:
//! поведение, публичный API, порядок веток, тексты логов/ошибок и видимости
//! сохранены как были):
//! - `facts` — bundle-факты активного бандла и блочные билдеры меди-промпта;
//! - `media` — `RequestMedia::empty/build` и аксессоры;
//! - `prompts` — тексты каталогов (image/video/refmod/excel/json/mesh/audio);
//! - `resolve` — резолв id → вложения (короткие алиасы + легаси hex);
//! - `tests` — тесты (перенесены как есть).

use crate::infra::ChatAttachment;

mod facts;
mod media;
mod prompts;
mod resolve;
#[cfg(test)]
mod tests;

// Реэкспорт = сохранение прежней достижимости (в HEAD модуль был одним файлом,
// имена `branch_doc_block`/`active_image_bundle_marker` жили прямо в нём).
// В lib-сборке часть имён выглядит «неиспользуемой» — их зовут только тесты через
// `use super::*;` (проверено прогоном №4 17.12.2026: снятие реэкспорта валит
// ТЕСТ-сборку `E0432` при зелёной lib). Гасим заведомо ложный сигнал.
#[allow(unused_imports)]
pub use facts::{
    active_image_bundle_facts, active_image_bundle_marker, agent_consumes_image_catalog,
    agent_receives_bundle_marker, branch_doc_block, full_media_prompt_block,
};
#[allow(unused_imports)]
pub(crate) use facts::media_prompt_block;

// ─────────────── F5 (29.10.26): маркер активного бандла ───────────────
// Корень инцидентов F4: агент НЕ ЗНАЕТ, какой бандл активен — знания о базе
// жили только в хвосте правил, а чек-лист говорил «теги обязательны»
// универсально. PRP F5 §3.2: runtime-контекст = данные, правила = текст —
// агент получает record-факт активного бандла тем же механизмом, что и
// блок `[ДОСТУПНЫЕ ИЗОБРАЖЕНИЯ]` (F1). SSOT один: `image_models_catalog.json`
// + `app_config.json` (та же цепочка, что у тулов: `media.rs::
// resolve_bundle_for_tools` / `media_lora.rs::active_lora_base`).

/// Факты активного бандла: marker-текст (инжектится в системный промпт) +
/// отдельные поля для лога.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveBundleFacts {
    /// Текст маркера — ровно то, что получит агент.
    pub marker: String,
    /// Имя бандла в каталоге (ключ `selected_bundle`).
    pub name: String,
    /// База (`lora_base` каталога): qwen / krea2 / - (не задана).
    pub base: String,
    /// ref-edit-режим каталога: native / edit_lora / нет.
    pub ref_edit: String,
}

impl ActiveBundleFacts {
    /// Record-факт активного бандла из записи каталога (НЕ инструкция:
    /// ветвление правил живёт в `image_editor.md`, по маркеру).
    fn from_entry(entry: &crate::infra::ImageBundleEntry) -> Self {
        let base = entry
            .lora_base
            .as_deref()
            .map(str::trim)
            .filter(|base| !base.is_empty());
        let base = base.unwrap_or("-");
        let base_line = if base == "-" {
            "base=- (в каталоге не указана)".to_string()
        } else {
            format!("base={}", base)
        };
        let ref_edit = match entry.ref_edit_mode {
            Some(crate::infra::RefEditMode::Native) => "native",
            Some(crate::infra::RefEditMode::EditLora) => "edit_lora",
            None => "нет",
        };
        let ref_edit_line = match entry.ref_edit_mode {
            Some(crate::infra::RefEditMode::Native) => {
                "ref_edit=native — референс-conditioning вшит в стек".to_string()
            }
            Some(crate::infra::RefEditMode::EditLora) => {
                let lora = entry.ref_edit_lora.as_deref().unwrap_or("");
                let preset = entry.ref_edit_preset.as_deref().unwrap_or("");
                format!(
                    "ref_edit=edit_lora — identity-лора {} подключается движком сама \
                     (preset={}, сила {:.2}; сила живёт в каталоге, не в сетке агента)",
                    if lora.is_empty() { "(стем не указан)" } else { lora },
                    if preset.is_empty() { "(не задан)" } else { preset },
                    entry.ref_edit_lora_strength
                )
            }
            None => "ref_edit=нет — редактирование по референсам не поддержано".to_string(),
        };
        let bundle_line = if entry.label.trim().is_empty() {
            format!("bundle={}", entry.name)
        } else {
            format!("bundle={} — «{}»", entry.name, entry.label)
        };
        let marker = format!(
            "[АКТИВНЫЙ БОНДЛ]\n{}\n{}\n{}",
            bundle_line, base_line, ref_edit_line
        );
        Self {
            marker,
            name: entry.name.clone(),
            base: base.to_string(),
            ref_edit: ref_edit.to_string(),
        }
    }
}

/// Активный бандл SSOT-цепочки по готовности файлов. Выбор юзера (
/// `selected_bundle` из конфига) → дефолт каталога; файлы бандла не
/// докачаны / бандл отсутствует в каталоге → `None`.
///
/// Fail-soft по PRP F5 §3.3: маркер — добавление к промпту, не условие
/// работоспособности; при деградации агент живёт как раньше, а причина
/// фиксируется в логе (правило честности §2.2) — боевая сессия не падает.
/// Полнота файлов проверяется как у `resolve_bundle_for_tools`:
/// маркер описывает работоспособный бандл, а не ожидание закачки.
fn marker_facts_from_selection(
    selected: Option<&str>,
    bundle_dir: &std::path::Path,
) -> Option<ActiveBundleFacts> {
    let selected = selected.map(str::trim).filter(|selected| !selected.is_empty());
    let entry = match selected {
        Some(name) => match crate::infra::bundle_by_name(name) {
            Some(entry) => entry,
            None => {
                log::warn!(
                    "[IMG] [АКТИВНЫЙ БОНДЛ] не собран: бандл «{}» (активный) в каталоге отсутствует",
                    name
                );
                return None;
            }
        },
        None => match crate::infra::default_bundle_entry() {
            Some(entry) => entry,
            None => {
                log::warn!(
                    "[IMG] [АКТИВНЫЙ БОНДЛ] не собран: в каталоге нет бандла по умолчанию"
                );
                return None;
            }
        },
    };
    let missing: Vec<&str> = entry
        .files
        .iter()
        .filter(|file| !bundle_dir.join(&file.filename).exists())
        .map(|file| file.filename.as_str())
        .collect();
    if !missing.is_empty() {
        log::warn!(
            "[IMG] [АКТИВНЫЙ БОНДЛ] не собран: у «{}» не скачаны файлы {}",
            entry.name,
            missing.join(", ")
        );
        return None;
    }
    Some(ActiveBundleFacts::from_entry(&entry))
}

/// Относительный путь документации баз от корня agents/ (решение юзера
/// 01.11.26: документация по каждой модели — отдельный файл).
const BRANCH_DOCS_REL: &str = "image-gen/backend/branches";

fn branch_doc_block_from(agents_root: &std::path::Path, base: &str) -> Option<String> {
    let base = base.trim();
    // base уходит в построение файлового пути; имена баз из каталога —
    // только [a-z0-9_-] (защита от traversal/мусора до join).
    let valid = !base.is_empty()
        && base
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if !valid {
        log::warn!("[IMG] [ВЕТКА БАЗЫ] пропущена: некорректное имя базы «{}»", base);
        return None;
    }
    let path = agents_root.join(BRANCH_DOCS_REL).join(format!("{}.md", base));
    match std::fs::read_to_string(&path) {
        Ok(doc) if !doc.trim().is_empty() => {
            Some(format!("[ВЕТКА БАЗЫ: {}]\n{}", base, doc.trim()))
        }
        Ok(_) => {
            log::warn!("[IMG] [ВЕТКА БАЗЫ] файл пустой: {}", path.display());
            None
        }
        Err(err) => {
            log::warn!("[IMG] [ВЕТКА БАЗЫ] файл не прочитан ({}): {}", path.display(), err);
            None
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ImageLocator {
    Request(usize),
    Message {
        message_id: String,
        message_index: usize,
        attachment_index: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ImageOrigin {
    CurrentRequest,
    History,
}

#[derive(Clone, Debug)]
struct ImageCandidate {
    /// Реальный id (легаси-схема: hex-хвост). Алиасы не стабильны между
    /// прогонами (нумерация от старых к новым), поэтому при сравнении
    /// вне одного build'а («id выживает удаление соседа») — надёжнее hex.
    id: String,
    /// Короткий алиас для промпта модели (F1, 29.10.26): модель получает
    /// ТОЛЬКО алиасы (`req_0`, `hist_01`…), сырой hex покидает хост только
    /// как легаси-путь резолва. Модель перестаёт пересказывать 16
    /// случайных hex-символов — источник зацикливания image_editor
    /// (сессия 1793282510012) устранён конструктивно.
    alias: String,
    locator: ImageLocator,
    origin: ImageOrigin,
    message_id: String,
    author: String,
    file_name: String,
    mime_type: String,
    context: String,
}

#[derive(Clone, Debug, Default)]
pub struct RequestMedia {
    request_attachments: Vec<ChatAttachment>,
    candidates: Vec<ImageCandidate>,
    /// Аудио-вложения текущего запроса (backing store для `aud_req_NN`).
    audio_request_attachments: Vec<ChatAttachment>,
    /// Аудио-кандидаты (mime audio/*): сэмплы голоса для voice-фн refmod-тулов
    /// (Этап 3). Алиасы `aud_req_NN` / `aud_hist_NN` — не пересекаются с
    /// image-кандидатами (`req_NN` / `hist_NN`).
    audio_candidates: Vec<ImageCandidate>,
    /// Все вложения (любого формата) текущего запроса + истории — структурные
    /// ссылки `{file_name, mime_type, file_path, is_dir, origin}` для графа
    /// (`user_message.output.attachments`) и allow-read тулов. Политика
    /// видимости 28.10.2026: не-image вложения — не «мусор», а полноправные
    /// данные с путями.
    attachment_refs: Vec<serde_json::Value>,
}
