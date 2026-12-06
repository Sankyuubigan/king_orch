//! 🎵 Нативные L4-тулы команды «Музыкальная студия» (`agents/audio-gen`).
//!
//! Порт `agents/*/tools/*.ts` на Rust по образцу [`super::psycho`]:
//! - `save_song_score` — партитура от `song_director` → `<slug>.song.json`
//!   в каталоге записи сессии (защита от перезаписи, как `save_neurosis_case`);
//! - `import_song_score` — приложенные пользователем `.song.json` → партитура
//!   для промпта (`{{ json_files }}`).
//!
//! Служебные поля маршрутизации (`action`, `director_notes_ru`) в файл НЕ
//! пишутся: `.song.json` — музыкальный документ, который пользователь открывает
//! в блокноте и прикладывает обратно.
//!
//! `render_audio` живёт в этом же модуле, но требует доступа к движку
//! `0xShug0/audio.cpp` (см. `plugin-audio-gen-engine`): без подключённого ядра
//! тул не регистрируется в реестре — мёртвая заглушка запрещена.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Обязательные музыкальные поля партитуры (контракт `signals/root.schema.json`).
const REQUIRED_FIELDS: [&str; 8] = [
    "title",
    "family",
    "tags",
    "bpm",
    "key_scale",
    "duration_sec",
    "lyrics",
    "abc_score",
];

/// Служебные поля маршрутизации: нужны графу, но не пользователю в файле.
const SERVICE_FIELDS: [&str; 2] = ["action", "director_notes_ru"];

/// Допустимые семейства движков.
const FAMILIES: [&str; 2] = ["ace_step", "yue2"];

/// `save_song_score` — сохранить партитуру в `.song.json` без перезаписи.
///
/// Вход: `{"score": <объект|JSON-строка>}`.
/// Выход: `{"saved_path", "file_name", "is_new", "score", "score_json_text"}`.
pub fn save_song_score(args_json: &str, write_dir: &Path) -> Result<Value, String> {
    let args = parse_args(args_json)?;
    let raw = args
        .get("score")
        .ok_or_else(|| "не передан score (ожидается объект партитуры)".to_string())?;
    let score = coerce_object(raw, "score")?;
    let score = normalize_score(score)?;

    let title = score
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("song")
        .to_string();
    let slug = safe_slug(&title);
    std::fs::create_dir_all(write_dir)
        .map_err(|e| format!("не удалось создать {}: {e}", write_dir.display()))?;
    let (path, is_new) = unique_path(write_dir, &slug, "song.json")?;

    let text = serde_json::to_string_pretty(&score)
        .map_err(|e| format!("не удалось сериализовать партитуру: {e}"))?;
    std::fs::write(&path, text.as_bytes())
        .map_err(|e| format!("не удалось записать {}: {e}", path.display()))?;

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();
    log::info!(
        "[audio_gen] партитура сохранена: {} (новая: {is_new})",
        path.display()
    );
    Ok(serde_json::json!({
        "saved_path": path.to_string_lossy(),
        "file_name": file_name,
        "is_new": is_new,
        "score": score,
        "score_json_text": text,
    }))
}

/// `import_song_score` — прочитать приложенные `.song.json`.
///
/// Вход: `{"files": "<каталог|файл|список>"}` (движок подставляет `{{ json_files }}`).
/// Пустой вход — НЕ ошибка: `has_score: false`, чтобы граф ушёл в ветку «создать
/// с нуля» (как `import_neurosis_case` у психотерапевта).
pub fn import_song_score(args_json: &str) -> Result<Value, String> {
    let args = parse_args(args_json)?;
    let files = args
        .get("files")
        .map(json_repr)
        .unwrap_or_default()
        .trim()
        .to_string();
    let paths = collect_json_files(&files)?;
    if paths.is_empty() {
        return Ok(serde_json::json!({
            "imported_count": 0,
            "has_score": false,
            "primary_score": Value::Null,
            "primary_path": "",
            "imported_scores_text": "",
        }));
    }

    let mut scores: Vec<(PathBuf, Value)> = Vec::new();
    for path in paths {
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("не удалось прочитать {}: {e}", path.display()))?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{} — не JSON партитуры: {e}", path.display()))?;
        let object = coerce_object(&value, &path.to_string_lossy())?;
        // Импорт терпимее сохранения: необязательные поля (seed, служебные)
        // допускаются, обязательные — проверяются.
        let score = normalize_score(object)?;
        scores.push((path, Value::Object(score)));
    }

    let mut text_parts: Vec<String> = Vec::new();
    for (path, score) in &scores {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        let pretty = serde_json::to_string_pretty(score).unwrap_or_default();
        text_parts.push(format!("### {name}\n```json\n{pretty}\n```"));
    }
    let (primary_path, primary_score) = scores
        .into_iter()
        .next()
        .expect("непустой список после проверки");
    log::info!(
        "[audio_gen] импортировано партитур: {} (основная: {})",
        text_parts.len(),
        primary_path.display()
    );
    Ok(serde_json::json!({
        "imported_count": text_parts.len(),
        "has_score": true,
        "primary_score": primary_score,
        "primary_path": primary_path.to_string_lossy(),
        "imported_scores_text": text_parts.join("\n\n"),
    }))
}

// ─────────────────────────── общие помощники ───────────────────────────

fn parse_args(args_json: &str) -> Result<Map<String, Value>, String> {
    let text = args_json.trim();
    if text.is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err("аргументы тула должны быть JSON-объектом".to_string()),
        Err(e) => Err(format!("аргументы тула — не JSON: {e}")),
    }
}

/// Значение может прийти объектом (движок подставил `{{ nodes.x.output.y }}`)
/// или JSON-строкой (модель написала партитуру текстом).
fn coerce_object(value: &Value, what: &str) -> Result<Map<String, Value>, String> {
    match value {
        Value::Object(map) => Ok(map.clone()),
        Value::String(text) => {
            let trimmed = text.trim();
            let inner: Value = serde_json::from_str(trimmed)
                .map_err(|e| format!("{what} — строка, но не JSON-объект: {e}"))?;
            match inner {
                Value::Object(map) => Ok(map),
                _ => Err(format!("{what} — JSON, но не объект")),
            }
        }
        Value::Null => Err(format!("{what} пуст (null)")),
        other => Err(format!("{what} должен быть объектом, получено: {other}")),
    }
}

/// Проверка обязательных полей + нормализация: seed, отсечение служебных полей.
fn normalize_score(mut score: Map<String, Value>) -> Result<Map<String, Value>, String> {
    let mut missing: Vec<&str> = Vec::new();
    for field in REQUIRED_FIELDS {
        let present = score
            .get(field)
            .map(|v| !v.is_null())
            .unwrap_or(false);
        if !present {
            missing.push(field);
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "в партитуре нет обязательных полей: {}",
            missing.join(", ")
        ));
    }

    let family = score
        .get("family")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if !FAMILIES.contains(&family.as_str()) {
        return Err(format!(
            "family '{family}' не поддерживается (допустимо: {})",
            FAMILIES.join(" | ")
        ));
    }
    score.insert("family".to_string(), Value::String(family));

    // seed: переданный сохраняем, отсутствующий генерируем — иначе повторный
    // рендер того же файла даст другой трек.
    let seed_ok = score
        .get("seed")
        .and_then(Value::as_i64)
        .map(|s| s >= 0)
        .unwrap_or(false);
    if !seed_ok {
        score.insert("seed".to_string(), Value::from(random_seed()));
    }

    for field in SERVICE_FIELDS {
        score.remove(field);
    }
    Ok(score)
}

/// Случайный seed без внешних крейтов: время + адрес стека.
fn random_seed() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as i64)
        .unwrap_or(0);
    let stack = &nanos as *const i64 as i64;
    (nanos ^ stack).unsigned_abs() as i64 % 4_294_967_296
}

/// Безопасное имя файла из заголовка: `Мой трек!` → `Мой_трек`.
fn safe_slug(title: &str) -> String {
    let mut out = String::new();
    for ch in title.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
        } else if ch.is_whitespace() || matches!(ch, '-' | '_' | '.' | ',' | '!' | '?' | ':' | ';') {
            if !out.ends_with('_') {
                out.push('_');
            }
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    let clipped: String = trimmed.chars().take(60).collect();
    if clipped.is_empty() {
        "song".to_string()
    } else {
        clipped
    }
}

/// `<slug>.<ext>`, при занятости — `<slug> (1).<ext>`, `(2)` и т.д.
fn unique_path(dir: &Path, slug: &str, ext: &str) -> Result<(PathBuf, bool), String> {
    let first = dir.join(format!("{slug}.{ext}"));
    if !first.exists() {
        return Ok((first, true));
    }
    for index in 1..10_000 {
        let candidate = dir.join(format!("{slug} ({index}).{ext}"));
        if !candidate.exists() {
            return Ok((candidate, true));
        }
    }
    Err(format!(
        "не удалось подобрать свободное имя для {slug}.{ext} в {}",
        dir.display()
    ))
}

/// `{{ json_files }}` приходит строкой: каталог, один файл или список через
/// `;`/`,`/перевод строки. Не-JSON и несуществующие пути отбрасываются молча —
/// это пользовательский ввод, а не контракт.
fn collect_json_files(raw: &str) -> Result<Vec<PathBuf>, String> {
    let text = raw.trim();
    if text.is_empty() || text == "[]" || text == "null" {
        return Ok(Vec::new());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) {
        for item in items {
            if let Some(path) = item.as_str() {
                candidates.push(PathBuf::from(path));
            }
        }
    } else {
        for part in text.split([';', ',', '\n', '\r']) {
            let part = part.trim().trim_matches('"');
            if !part.is_empty() {
                candidates.push(PathBuf::from(part));
            }
        }
    }

    let mut files: Vec<PathBuf> = Vec::new();
    for candidate in candidates {
        if candidate.is_dir() {
            let entries = std::fs::read_dir(&candidate)
                .map_err(|e| format!("не удалось прочитать {}: {e}", candidate.display()))?;
            let mut dir_files: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| is_json(p))
                .collect();
            dir_files.sort();
            files.extend(dir_files);
        } else if candidate.is_file() && is_json(&candidate) {
            files.push(candidate);
        }
    }
    Ok(files)
}

fn is_json(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("json"))
        .unwrap_or(false)
}

fn json_repr(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ko_audio_gen_{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("каталог теста");
        dir
    }

    fn score_json() -> String {
        serde_json::json!({
            "action": "render",
            "director_notes_ru": "служебное",
            "title": "Ночной город",
            "family": "ace_step",
            "tags": "synthwave, male vocal",
            "bpm": 96,
            "key_scale": "A minor",
            "duration_sec": 120,
            "lyrics": "[Verse 1]\nОгни в окнах",
            "abc_score": ""
        })
        .to_string()
    }

    #[test]
    fn save_writes_clean_file_and_strips_service_fields() {
        let dir = temp_dir("save");
        let args = serde_json::json!({ "score": score_json() }).to_string();
        let out = save_song_score(&args, &dir).expect("сохранение");
        assert_eq!(out["is_new"], true);
        assert_eq!(out["file_name"], "Ночной_город.song.json");
        let saved = out["score"].as_object().expect("объект");
        assert!(!saved.contains_key("action"), "служебное поле не пишется");
        assert!(!saved.contains_key("director_notes_ru"));
        assert!(saved["seed"].as_i64().unwrap_or(-1) >= 0, "seed добавлен");
        let text = std::fs::read_to_string(out["saved_path"].as_str().unwrap()).expect("файл");
        assert!(text.contains("\"title\": \"Ночной город\""));
        assert!(!text.contains("director_notes_ru"));
    }

    #[test]
    fn save_never_overwrites() {
        let dir = temp_dir("overwrite");
        let args = serde_json::json!({ "score": score_json() }).to_string();
        let first = save_song_score(&args, &dir).expect("первый");
        let second = save_song_score(&args, &dir).expect("второй");
        assert_ne!(first["saved_path"], second["saved_path"]);
        assert_eq!(second["file_name"], "Ночной_город (1).song.json");
    }

    #[test]
    fn save_keeps_given_seed() {
        let dir = temp_dir("seed");
        let mut score: Value = serde_json::from_str(&score_json()).unwrap();
        score["seed"] = Value::from(4242);
        let args = serde_json::json!({ "score": score }).to_string();
        let out = save_song_score(&args, &dir).expect("сохранение");
        assert_eq!(out["score"]["seed"], 4242);
    }

    #[test]
    fn save_rejects_missing_fields_and_bad_family() {
        let dir = temp_dir("invalid");
        let args = serde_json::json!({ "score": { "title": "x" } }).to_string();
        let err = save_song_score(&args, &dir).unwrap_err();
        assert!(err.contains("обязательных полей"), "{err}");

        let mut score: Value = serde_json::from_str(&score_json()).unwrap();
        score["family"] = Value::from("suno");
        let args = serde_json::json!({ "score": score }).to_string();
        let err = save_song_score(&args, &dir).unwrap_err();
        assert!(err.contains("не поддерживается"), "{err}");
    }

    #[test]
    fn import_empty_is_not_error() {
        let out = import_song_score("{\"files\": \"\"}").expect("пустой импорт");
        assert_eq!(out["imported_count"], 0);
        assert_eq!(out["has_score"], false);
        assert!(out["primary_score"].is_null());
    }

    #[test]
    fn import_reads_directory_and_returns_primary() {
        let dir = temp_dir("import");
        let args = serde_json::json!({ "score": score_json() }).to_string();
        save_song_score(&args, &dir).expect("сохранение");
        let files = serde_json::json!({ "files": dir.to_string_lossy() }).to_string();
        let out = import_song_score(&files).expect("импорт");
        assert_eq!(out["imported_count"], 1);
        assert_eq!(out["has_score"], true);
        assert_eq!(out["primary_score"]["title"], "Ночной город");
        assert!(out["imported_scores_text"]
            .as_str()
            .unwrap()
            .contains("Ночной город"));
    }
}
