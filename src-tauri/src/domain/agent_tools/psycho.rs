//! 🧠 Нативные L4-тулы команды «Психотерапевт» — порт
//! `agents/psychotherapist/tools/*.ts` 1-в-1.
//!
//! Контракт ноды сохранён дословно: вход — JSON-строка (как `Deno.args[0]`),
//! выход — JSON-объект (как stdout), любая невалидность — честный текст
//! (в TS это `exit(1)`: движок превращал ненулевой код в ошибку ноды).
//!
//! Отличие от TS, объявленное честно: **порядок ключей** в `case_json_text`.
//! JS `JSON.stringify(obj, null, 2)` печатает ключи в порядке вставки
//! (target, core, f1, f0, e1..e9), `serde_json` — по алфавиту. Текст кейса
//! виден пользователю (фенс-блок `neurosis_case` в чате), поэтому здесь он
//! собирается ВРУЧНУЮ в каноническом порядке — иначе файл кейса и его копия
//! в чате отличались бы от эталона владельца.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Гейт конкретной жизненной ситуации (e6).
const SITUATION_GATE: &str = "e6";

/// Предпосылки защитного слоя для перехода к вскрытию Ядра (e3) без e6.
pub(crate) const DEFENSE_PREREQS: [&str; 5] = ["e1", "e2", "e5", "e8", "e9"];

/// Гейты принятия вектора: e4 (самооценка) и e7 (эмоция) НЕ гейтят — опорный контекст.
const GATES: [&str; 7] = ["e1", "e2", "e3", "e5", "e6", "e8", "e9"];

pub(crate) const E_KEYS: [&str; 9] = ["e1", "e2", "e3", "e4", "e5", "e6", "e7", "e8", "e9"];

const NONE: &str = "none";

/// Каталог сквозных векторов — SSOT (конверсии Безопасности,
/// `database/conversions_patterns.md`). Литерал → ([Ядро, Защита, Симптом],
/// житейская суть боли e3). Текст e3 живёт здесь, а не в сигнале модели:
/// id и текст не могут разойтись (Q7/Q9 спеца).
pub(crate) const PATTERN_VECTORS: [(&str, [i64; 3], &str); 9] = [
    (
        "Core 5 | Protection 7 | Symptom 1",
        [5, 7, 1],
        "ужас полного истощения, беспомощности и выжатости перед требованиями среды",
    ),
    (
        "Core 1 | Protection 4 | Symptom 2",
        [1, 4, 2],
        "страх оказаться плохим и неправильным, заслужить осуждение",
    ),
    (
        "Core 9 | Protection 6 | Symptom 3",
        [9, 6, 3],
        "страх прямого конфликта, разрыва связи и остаться отвергнутым",
    ),
    (
        "Core 7 | Protection 1 | Symptom 4",
        [7, 1, 4],
        "страх оказаться запертым в боли и жёстких ограничениях",
    ),
    (
        "Core 2 | Protection 8 | Symptom 5",
        [2, 8, 5],
        "страх оказаться никому не нужным и остаться в одиночестве",
    ),
    (
        "Core 3 | Protection 9 | Symptom 6",
        [3, 9, 6],
        "ощущение, что без внешних побед и признания я никто",
    ),
    (
        "Core 8 | Protection 5 | Symptom 7",
        [8, 5, 7],
        "страх быть раздавленным, униженным и подчинённым чужой воле",
    ),
    (
        "Core 4 | Protection 2 | Symptom 8",
        [4, 2, 8],
        "ощущение, что со мной что-то фундаментально не так и я лишний в жизни",
    ),
    (
        "Core 6 | Protection 3 | Symptom 9",
        [6, 3, 9],
        "страх остаться без опоры, быть преданным и погибнуть в одиночку",
    ),
];

pub(crate) fn pattern_vector(literal: &str) -> Option<[i64; 3]> {
    PATTERN_VECTORS
        .iter()
        .find(|(key, _, _)| *key == literal)
        .map(|(_, v, _)| *v)
}

/// Житейская суть боли e3 по литералу вектора (SSOT каталога).
pub(crate) fn pattern_vector_e3(literal: &str) -> Option<&'static str> {
    PATTERN_VECTORS
        .iter()
        .find(|(key, _, _)| *key == literal)
        .map(|(_, _, e3)| *e3)
}

/// Порт `JSON.stringify(value)` для вставки в текст ошибки.
pub(crate) fn json_repr(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

/// Порт `slice(0, 100)` — обрезка по СИМВОЛАМ (байтовый срез паниковал бы).
fn clip(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

/// `trim` + заглавная первая буква (порт `capFirst`, многобайтово-безопасно).
pub(crate) fn cap_first(text: &str) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        None => String::new(),
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

/// Разбор входа: непустая строка → JSON-объект (порт `parseInput`-семейства).
pub(crate) fn parse_input_object(raw: &str, hint: &str) -> Result<Value, String> {
    if raw.trim().is_empty() {
        return Err(format!("пустой вход: ожидался JSON-объект с {hint}"));
    }
    let parsed: Value = serde_json::from_str(raw).map_err(|_| {
        format!(
            "вход не является валидным JSON: {}",
            clip(raw, 100)
        )
    })?;
    match &parsed {
        Value::Object(_) => Ok(parsed),
        _ => Err(format!("вход обязан быть JSON-объектом с {hint}")),
    }
}

// ───────────────────────────── compute_pattern_type ─────────────────────────────

/// Для e6 (ситуация-запуск) обязателен машинно-проверяемый статус `e6_state = "life_event"`,
/// чтобы соматический или пустой ввод не прошёл гейт даже при ошибочном bool.
fn e6_is_life_event(obj: &Value) -> bool {
    obj.get("e6_state").and_then(|v| v.as_str()) == Some("life_event")
}

/// Элемент доказан = пользователь сам подтвердил (bool-канал) И дал формулировку.
fn proven(obj: &Value, key: &str) -> bool {
    if key == SITUATION_GATE && !e6_is_life_event(obj) {
        return false;
    }
    if obj.get(key) != Some(&Value::Bool(true)) {
        return false;
    }
    obj.get(&format!("{key}_text"))
        .and_then(|v| v.as_str())
        .map(|t| !t.trim().is_empty())
        .unwrap_or(false)
}

/// Чистый элемент кейса: формулировка пользователя или честное `false`.
fn element(obj: &Value, key: &str) -> Value {
    if !proven(obj, key) {
        return Value::Bool(false);
    }
    match obj.get(&format!("{key}_text")).and_then(|v| v.as_str()) {
        Some(text) => Value::String(cap_first(text)),
        None => Value::Bool(false),
    }
}

fn build_case_report(obj: &Value, core: &str, floor1: &str, floor0: &str) -> Value {
    let raw_target = obj.get("target").and_then(|v| v.as_str()).unwrap_or("");
    let mut map = serde_json::Map::new();
    map.insert("target".to_string(), Value::String(cap_first(raw_target)));
    map.insert("core_type".to_string(), Value::String(core.to_string()));
    map.insert("floor1_type".to_string(), Value::String(floor1.to_string()));
    map.insert("floor0_type".to_string(), Value::String(floor0.to_string()));
    for key in E_KEYS {
        map.insert(key.to_string(), element(obj, key));
    }
    Value::Object(map)
}

/// `refusal` ДО объявления — ранний отказ без разбора отчёта.
fn refusal(reason: &str) -> Value {
    let mut elements = serde_json::Map::new();
    for key in E_KEYS {
        elements.insert(key.to_string(), Value::Bool(false));
    }
    let mut report = serde_json::Map::new();
    report.insert("target".to_string(), Value::String(String::new()));
    report.insert("core_type".to_string(), Value::String(NONE.to_string()));
    report.insert("floor1_type".to_string(), Value::String(NONE.to_string()));
    report.insert("floor0_type".to_string(), Value::String(NONE.to_string()));
    for (k, v) in elements {
        report.insert(k, v);
    }
    json!({
        "pattern_found": false,
        "has_situation": false,
        "core_ready": false,
        "reason": reason,
        "pattern_vector": NONE,
        "core_type": NONE,
        "floor1_type": NONE,
        "floor0_type": NONE,
        "case_report": Value::Object(report),
    })
}

/// Механическая проверка пар `eN/eN_text` и одного сквозного вектора
/// (`vector_override` от `core_hypothesizer`).
pub fn compute_pattern_type_with_vector(report: &Value, vector_override: Option<&str>) -> Value {
    let parsed: Value = match report {
        Value::String(raw) => match serde_json::from_str(raw) {
            Ok(value) => value,
            Err(_) => return refusal("отчёт валидатора не является валидным JSON"),
        },
        other => other.clone(),
    };
    let Value::Object(_) = &parsed else {
        return refusal("значение сигнала не объект");
    };

    let has_situation = proven(&parsed, SITUATION_GATE);
    let core_ready = has_situation && DEFENSE_PREREQS.iter().all(|e| proven(&parsed, e));
    // Детерминированный список недостающих элементов защитного слоя (без e6,
    // так как ситуация уже отсечена гейтом has_situation выше).
    let missing_defense_elements: Vec<&str> = DEFENSE_PREREQS
        .iter()
        .copied()
        .filter(|e| !proven(&parsed, e))
        .collect();
    let missing_defense_elements_text = missing_defense_elements.join(", ");
    let unproven: Vec<&str> = GATES
        .iter()
        .copied()
        .filter(|e| !proven(&parsed, e))
        .collect();

    let refuse = |reason: String, vector: String| -> Value {
        json!({
            "pattern_found": false,
            "has_situation": has_situation,
            "core_ready": core_ready,
            "missing_defense_elements": missing_defense_elements,
            "missing_defense_elements_text": missing_defense_elements_text,
            "reason": reason,
            "pattern_vector": vector,
            "vector_1_e3": "",
            "core_type": NONE,
            "floor1_type": NONE,
            "floor0_type": NONE,
            "case_report": build_case_report(&parsed, NONE, NONE, NONE),
        })
    };

    let vector_raw = vector_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_default();
    if vector_raw.is_empty() {
        return refuse(
            "вектор не передан: аргумент vector от core_hypothesizer пуст или отсутствует"
                .to_string(),
            NONE.to_string(),
        );
    }
    if vector_raw == NONE {
        let reason = if unproven.is_empty() {
            "все факты подтверждены, но core_hypothesizer не выбрал вектор (vector='none') — нужен добор данных".to_string()
        } else {
            format!(
                "вектор не выбран (vector='none'): не подтверждены самим пользователем: {} — нужен добор данных",
                unproven.join(", ")
            )
        };
        return refuse(reason, NONE.to_string());
    }
    let Some(vector) = pattern_vector(&vector_raw) else {
        return refuse(
            format!("мусор вместо вектора: \"{vector_raw}\" — допустимы только 9 векторов каталога"),
            vector_raw,
        );
    };
    if !unproven.is_empty() {
        return refuse(
            format!(
                "вектор \"{vector_raw}\" не принимается: не подтверждены самим пользователем: {}",
                unproven.join(", ")
            ),
            vector_raw,
        );
    }

    let [core, floor1, floor0] = vector;
    json!({
        "pattern_found": true,
        "has_situation": has_situation,
        "core_ready": core_ready,
        "missing_defense_elements": missing_defense_elements,
        "missing_defense_elements_text": missing_defense_elements_text,
        "reason": format!("сквозной вектор принят: все гейты подтверждены парами eN/eN_text ({vector_raw})"),
        "pattern_vector": vector_raw,
        "vector_1_e3": pattern_vector_e3(&vector_raw).unwrap_or(""),
        "core_type": core.to_string(),
        "floor1_type": floor1.to_string(),
        "floor0_type": floor0.to_string(),
        "case_report": build_case_report(&parsed, &core.to_string(), &floor1.to_string(), &floor0.to_string()),
    })
}

/// Дверь ноды: `{"report": …, "vector"?: …}` → вердикт.
pub fn compute_pattern_tool(args_json: &str) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полем report")?;
    if !matches!(parsed, Value::Object(_)) {
        return Err("вход обязан быть JSON-объектом с полем report".to_string());
    }
    let Some(report) = parsed.get("report") else {
        return Err("поле report обязательно".to_string());
    };
    let vector_override = match parsed.get("vector") {
        None => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed == NONE || pattern_vector(trimmed).is_none() {
                return Err(format!(
                    "невалидный vector от core_hypothesizer: \"{trimmed}\" — допустимы только 9 векторов каталога"
                ));
            }
            Some(trimmed)
        }
        Some(other) => {
            return Err(format!(
                "аргумент vector обязан быть строкой из 9 векторов каталога, получено {}",
                json_repr(other)
            ));
        }
    };
    Ok(compute_pattern_type_with_vector(report, vector_override))
}

// ───────────────────────────── read_pattern_sections ─────────────────────────────

/// Цифра типа 1..9 из СТРОКИ сигнала (этажи приходят строками "1".."9").
fn parse_type_digit(raw: Option<&Value>, label: &str) -> Result<i64, String> {
    let Some(Value::String(text)) = raw else {
        return Err(format!(
            "{label} обязан быть строкой-цифрой 1..9, получено {}",
            json_repr(raw.unwrap_or(&Value::Null))
        ));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!(
            "{label}: мусор вместо цифры — {}",
            json_repr(&Value::String(text.clone()))
        ));
    }
    let parsed: i64 = trimmed
        .parse()
        .map_err(|_| format!("{label}: мусор вместо цифры — {}", json_repr(&Value::String(text.clone()))))?;
    if !(1..=9).contains(&parsed) {
        return Err(format!("{label}: {parsed} вне диапазона 1..9"));
    }
    Ok(parsed)
}

/// Нормализация пути без обращения к ФС: убирает `.` и разворачивает `..`.
/// Нужна обеим сторонам сравнения — иначе `src-tauri\..\agents` и
/// `agents\psychotherapist\...` не считались бы одним корнем (ложный отказ).
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push("..");
                }
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// Путь внутри `agents/`, резолв от корня (не от CWD). Выход за `agents/` — отказ.
pub(crate) fn resolve_agents_file(agents_root: &Path, rel: &str) -> Result<PathBuf, String> {
    let root = normalize_path(agents_root);
    let target = normalize_path(&agents_root.join(rel));
    if target != root && !target.starts_with(&root) {
        return Err(format!(
            "файл '{rel}' выходит за пределы agents/: {}",
            target.display()
        ));
    }
    Ok(target)
}

/// Текст секции: от строки заголовка до следующего заголовка H1/H2 или EOF.
/// Rust-`regex` без look-around, поэтому TS-шаблон `^<h>(?=\s|$).*$` переписан
/// эквивалентом `^<h>(?:[ \t\r].*)?$` (та же логика, что в `assist::ReadSection`).
pub(crate) fn read_section(content: &str, heading: &str) -> Result<String, String> {
    let escaped = regex::escape(heading);
    let heading_re = regex::Regex::new(&format!(r"(?m)^{escaped}(?:[ \t\r].*)?$"))
        .map_err(|e| format!("регулярка заголовка: {e}"))?;
    let Some(m) = heading_re.find(content) else {
        return Err(format!("секция с заголовком \"{heading}\" не найдена"));
    };
    let start = m.start();
    let after = m.end();
    let next_re = regex::Regex::new(r"(?m)^#{1,2}[ \t]").expect("константная регулярка");
    let end = match next_re.find(&content[after..]) {
        Some(n) => after + n.start(),
        None => content.len(),
    };
    Ok(content[start..end].trim().to_string())
}

fn floor_block(label: &str, pattern: i64, content: &str) -> Result<String, String> {
    let section = read_section(content, &format!("## {pattern}"))?;
    Ok(format!(
        "=== {label} — лечебный паттерн: Тип {pattern} ===\n{section}"
    ))
}

/// `read_pattern_sections`: три лечебных паттерна по этажам невроза.
pub fn read_pattern_sections(args_json: &str, agents_root: &Path) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полями file, core, floor1, floor0")?;
    let rel = match parsed.get("file").and_then(|v| v.as_str()) {
        Some(text) if !text.trim().is_empty() => text.trim().to_string(),
        _ => return Err("поле file обязательно (путь к базе от корня agents/)".to_string()),
    };
    let core = parse_type_digit(parsed.get("core"), "core")?;
    let floor1 = match parsed.get("floor1") {
        Some(v) if !v.is_null() => Some(parse_type_digit(Some(v), "floor1")?),
        _ => None,
    };
    let floor0 = match parsed.get("floor0") {
        Some(v) if !v.is_null() => Some(parse_type_digit(Some(v), "floor0")?),
        _ => None,
    };

    let target = resolve_agents_file(agents_root, &rel)?;
    if !target.exists() {
        return Err(format!("файл не найден: {}", target.display()));
    }
    let db = std::fs::read_to_string(&target)
        .map_err(|e| format!("файл не читается ({}): {e}", target.display()))?;

    let core_content = floor_block("ЭТАЖ -2 (ЯДРО — Триада Травмы; элементы 3, 6, 9)", core, &db)?;
    let mut blocks = vec![core_content.clone()];
    if let Some(f1) = floor1 {
        blocks.push(floor_block("ЭТАЖ -1 (элементы 2, 5, 8)", f1, &db)?);
    }
    if let Some(f0) = floor0 {
        blocks.push(floor_block("ЭТАЖ 0 (элементы 1, 4, 7)", f0, &db)?);
    }
    let content = blocks.join("\n\n");

    Ok(json!({
        "content": content,
        "core_content": core_content,
        "floor0": floor0,
        "floor1": floor1,
        "core": core,
    }))
}

// ───────────────────────────── кейс: форма и текст ─────────────────────────────

/// Чистый кейс в каноническом порядке полей (эталон владельца).
#[derive(Debug, Clone, PartialEq)]
pub struct CaseJson {
    pub target: String,
    pub core_type: i64,
    pub floor1_type: i64,
    pub floor0_type: i64,
    /// e1..e9: текст пользователя или честное `false`.
    pub elements: [Option<String>; 9],
}

impl CaseJson {
    /// Порт `JSON.stringify(case, null, 2)` — ключи в КАНОНИЧЕСКОМ порядке.
    pub fn to_pretty_json(&self) -> String {
        use serde_json::Value as V;
        let mut lines: Vec<String> = Vec::new();
        lines.push("{".to_string());
        let stringify = |v: &V| serde_json::to_string(v).unwrap_or_else(|_| "null".to_string());
        lines.push(format!(
            "  \"target\": {},",
            stringify(&V::String(self.target.clone()))
        ));
        lines.push(format!("  \"core_type\": {},", self.core_type));
        lines.push(format!("  \"floor1_type\": {},", self.floor1_type));
        lines.push(format!("  \"floor0_type\": {},", self.floor0_type));
        for (i, key) in E_KEYS.iter().enumerate() {
            let rendered = match &self.elements[i] {
                Some(text) => stringify(&V::String(text.clone())),
                None => "false".to_string(),
            };
            let comma = if i + 1 == E_KEYS.len() { "" } else { "," };
            lines.push(format!("  \"{key}\": {rendered}{comma}"));
        }
        lines.push("}".to_string());
        lines.join("\n")
    }

    pub fn to_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("target".to_string(), Value::String(self.target.clone()));
        map.insert("core_type".to_string(), json!(self.core_type));
        map.insert("floor1_type".to_string(), json!(self.floor1_type));
        map.insert("floor0_type".to_string(), json!(self.floor0_type));
        for (i, key) in E_KEYS.iter().enumerate() {
            map.insert(
                (*key).to_string(),
                match &self.elements[i] {
                    Some(text) => Value::String(text.clone()),
                    None => Value::Bool(false),
                },
            );
        }
        Value::Object(map)
    }
}

/// Порт `parseCaseJson` (import): строгая форма, поля пересобраны канонически.
pub fn parse_case_json(raw: &Value, file_name: &str) -> Result<CaseJson, String> {
    let Value::Object(obj) = raw else {
        return Err(format!(
            "{file_name}: ожидался JSON-объект кейса, получено {}",
            clip(&json_repr(raw), 200)
        ));
    };
    let target = obj
        .get("target")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if target.is_empty() {
        return Err(format!(
            "{file_name}: target обязан быть непустой строкой (мишень разбора)"
        ));
    }
    let type_digit = |key: &str| -> Result<i64, String> {
        let value = obj.get(key).unwrap_or(&Value::Null);
        match value.as_i64() {
            Some(n) if (1..=9).contains(&n) => Ok(n),
            _ => Err(format!(
                "{file_name}: {key} обязан быть целым числом 1..9, получено {}",
                json_repr(value)
            )),
        }
    };
    let mut elements: [Option<String>; 9] = Default::default();
    for (i, key) in E_KEYS.iter().enumerate() {
        let value = obj.get(*key).unwrap_or(&Value::Null);
        elements[i] = match value {
            Value::Bool(false) => None,
            Value::String(text) => {
                if text.trim().is_empty() {
                    return Err(format!(
                        "{file_name}: {key} — пустая строка вместо вердикт-текста или false"
                    ));
                }
                Some(text.clone())
            }
            other => {
                return Err(format!(
                    "{file_name}: {key} обязан быть вердикт-текстом или false, получено {}",
                    json_repr(other)
                ))
            }
        };
    }
    Ok(CaseJson {
        target,
        core_type: type_digit("core_type")?,
        floor1_type: type_digit("floor1_type")?,
        floor0_type: type_digit("floor0_type")?,
        elements,
    })
}

/// Порт `buildCaseJson` (save): та же форма, тексты eN сохраняются как есть.
pub fn build_case_json(case_report: &Value) -> Result<CaseJson, String> {
    let Value::Object(obj) = case_report else {
        return Err("case: ожидался JSON-объект чистого кейс-отчёта".to_string());
    };
    let target = obj
        .get("target")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if target.is_empty() {
        return Err("target: обязана быть непустая строка (мишень разбора)".to_string());
    }
    let type_digit = |key: &str| -> Result<i64, String> {
        let value = obj.get(key).unwrap_or(&Value::Null);
        let Value::String(text) = value else {
            return Err(format!(
                "{key} обязан быть строкой-цифрой 1..9, получено {}",
                json_repr(value)
            ));
        };
        let trimmed = text.trim();
        if trimmed.is_empty() || !trimmed.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("{key}: мусор вместо цифры — {}", json_repr(value)));
        }
        let parsed: i64 = trimmed
            .parse()
            .map_err(|_| format!("{key}: мусор вместо цифры — {}", json_repr(value)))?;
        if !(1..=9).contains(&parsed) {
            return Err(format!("{key}: {parsed} вне диапазона 1..9"));
        }
        Ok(parsed)
    };
    let mut elements: [Option<String>; 9] = Default::default();
    // ПОРЯДОК ВАЛИДАЦИИ как в TS: сначала цифры этажей, потом элементы —
    // при полностью битом входе текст ошибки обязан совпасть с эталоном.
    let core_type = type_digit("core_type")?;
    let floor1_type = type_digit("floor1_type")?;
    let floor0_type = type_digit("floor0_type")?;
    for (i, key) in E_KEYS.iter().enumerate() {
        let value = obj.get(*key).unwrap_or(&Value::Null);
        elements[i] = match value {
            Value::Bool(false) => None,
            Value::String(text) if !text.trim().is_empty() => Some(text.clone()),
            other => {
                return Err(format!(
                    "{key}: ожидался текст пользователя или false, получено {}",
                    json_repr(other)
                ))
            }
        };
    }
    Ok(CaseJson {
        target,
        core_type,
        floor1_type,
        floor0_type,
        elements,
    })
}

/// Имя файла кейса: `<core>тип - <slug>.json` (порт `caseFileName`).
pub fn case_file_name(core_type: i64, target: &str) -> String {
    let sanitized: String = target
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let collapsed: String = sanitized.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed: String = collapsed.trim().chars().take(80).collect();
    let slug = trimmed
        .trim_end_matches(|c| c == '.' || c == ' ')
        .trim()
        .to_string();
    let reserved = regex::Regex::new(r"(?i)^(con|prn|aux|nul|com[1-9]|lpt[1-9])$")
        .expect("константная регулярка");
    let safe = if slug.is_empty() || reserved.is_match(&slug) {
        "Без названия".to_string()
    } else {
        slug
    };
    format!("{core_type}тип - {safe}.json")
}

/// Идемпотентный never-overwrite save: createNew + дедуп ревизий `(1)..(99)`.
/// Возвращает `(saved_path, file_name, is_new)`.
pub fn save_never_overwrite(
    dir: &Path,
    file_name: &str,
    text: &str,
) -> Result<(String, String, bool), String> {
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("не удалось создать {}: {e}", dir.display()))?;
    let stem = file_name.strip_suffix(".json").unwrap_or(file_name);
    for n in 0..=99 {
        let name = if n == 0 {
            file_name.to_string()
        } else {
            format!("{stem} ({n}).json")
        };
        let path = dir.join(&name);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(text.as_bytes())
                    .map_err(|e| format!("запись {} не удалась: {e}", path.display()))?;
                return Ok((path.display().to_string(), name, true));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let existing = std::fs::read_to_string(&path)
                    .map_err(|e| format!("чтение {} не удалось: {e}", path.display()))?;
                if existing == text {
                    return Ok((path.display().to_string(), name, false));
                }
            }
            Err(e) => return Err(format!("запись {} не удалась: {e}", path.display())),
        }
    }
    Err(format!(
        "все 99 ревизий заняты другим содержимым: {file_name}"
    ))
}

/// `save_neurosis_case`: сохранение чистого кейса юзера.
pub fn save_neurosis_case(args_json: &str, write_dir: &Path) -> Result<Value, String> {
    let parsed: Value = if args_json.trim().is_empty() {
        return Err("пустой вход: ожидался JSON-объект {case}".to_string());
    } else {
        serde_json::from_str(args_json)
            .map_err(|e| format!("вход — не валидный JSON: {e}"))?
    };
    let Value::Object(_) = &parsed else {
        return Err("вход обязан быть JSON-объектом {case}".to_string());
    };
    let Some(raw_case) = parsed.get("case") else {
        return Err("поле case обязательно (чистый кейс-отчёт ноды compute_pattern)".to_string());
    };
    let case_value: Value = match raw_case {
        Value::String(text) => serde_json::from_str(text)
            .map_err(|e| format!("case — не валидный JSON: {e}"))?,
        other => other.clone(),
    };
    let case_json = build_case_json(&case_value)?;
    let case_json_text = case_json.to_pretty_json();
    let file_name = case_file_name(case_json.core_type, &case_json.target);
    let (saved_path, file_name, is_new) = save_never_overwrite(write_dir, &file_name, &case_json_text)?;
    Ok(json!({
        "saved_path": saved_path,
        "file_name": file_name,
        "is_new": is_new,
        "case_json": case_json.to_value(),
        "case_json_text": case_json_text,
    }))
}

// ───────────────────────────── import_neurosis_case ─────────────────────────────

/// Блок одного кейса для инжекта в task-шаблоны агентов.
pub fn case_block(file_name: &str, case: &CaseJson) -> String {
    format!(
        "=== ИМПОРТИРОВАННЫЙ КЕЙС (из файла \"{file_name}\") ===\n```neurosis_case\n{}\n```",
        case.to_pretty_json()
    )
}

/// `import_neurosis_case`: распаковка приложенных юзером JSON-кейсов.
/// Нет вложений вообще — НЕ ошибка (`imported_count: 0`).
pub fn import_neurosis_case(args_json: &str) -> Result<Value, String> {
    let parsed: Value = if args_json.trim().is_empty() {
        return Err(
            "пустой вход: ожидался JSON-объект {files} (каталог {{ json_files }} из args ноды)"
                .to_string(),
        );
    } else {
        serde_json::from_str(args_json).map_err(|e| format!("вход — не валидный JSON: {e}"))?
    };
    let Value::Object(_) = &parsed else {
        return Err("вход обязан быть JSON-объектом {files}".to_string());
    };
    let files_arg = parsed
        .get("files")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    // Каталог: пустая строка — вложений нет.
    let text = files_arg.trim().to_string();
    let refs: Vec<Value> = if text.is_empty() {
        Vec::new()
    } else {
        let catalog: Value = serde_json::from_str(&text)
            .map_err(|_| format!("каталог вложений обязан быть JSON-массивом, получено {}", clip(&text, 200)))?;
        let Value::Array(items) = catalog else {
            return Err(format!(
                "каталог вложений обязан быть JSON-массивом, получено {}",
                clip(&text, 200)
            ));
        };
        items
    };

    let mut imported: Vec<Value> = Vec::new();
    let mut imported_pairs: Vec<(String, CaseJson)> = Vec::new();
    for (index, entry) in refs.iter().enumerate() {
        let Value::Object(obj) = entry else {
            return Err(format!(
                "каталог[{index}]: ожидался объект {{file_name, file_path, origin}}"
            ));
        };
        let path = obj
            .get("file_path")
            .and_then(|v| v.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("каталог[{index}]: file_path обязана быть непустой строкой"))?
            .to_string();
        let file_name = obj
            .get("file_name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&path)
            .to_string();
        let origin = obj
            .get("origin")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("{file_name}: файл не прочитан ({path}): {e}"))?;
        let raw: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{file_name}: содержимое — не валидный JSON: {e}"))?;
        let case = parse_case_json(&raw, &file_name)?;
        imported.push(json!({
            "file_name": file_name.clone(),
            "origin": origin,
            "case": case.to_value(),
        }));
        log::debug!("import: {file_name} → ok ({})", imported.len());
        imported_pairs.push((file_name, case));
    }

    let imported_cases_text = imported_pairs
        .iter()
        .map(|(file_name, case_json)| case_block(file_name, case_json))
        .collect::<Vec<_>>()
        .join("\n\n");

    Ok(json!({
        "imported_count": imported.len(),
        "imported_cases": imported,
        "imported_cases_text": imported_cases_text,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_report() -> Value {
        let mut map = serde_json::Map::new();
        map.insert("target".to_string(), json!("страх потери данных"));
        map.insert("e6_state".to_string(), json!("life_event"));
        for key in E_KEYS {
            map.insert(key.to_string(), Value::Bool(true));
            map.insert(format!("{key}_text"), json!(format!("текст {key}")));
        }
        Value::Object(map)
    }

    #[test]
    fn accepted_vector_produces_case_report() {
        let out = compute_pattern_type_with_vector(
            &full_report(),
            Some("Core 5 | Protection 7 | Symptom 1"),
        );
        assert_eq!(out["pattern_found"], true);
        assert_eq!(out["has_situation"], true);
        assert_eq!(out["core_ready"], true);
        assert_eq!(out["core_type"], "5");
        assert_eq!(out["floor1_type"], "7");
        assert_eq!(out["floor0_type"], "1");
        assert_eq!(out["case_report"]["target"], "Страх потери данных");
        assert_eq!(out["case_report"]["e1"], "Текст e1");
    }

    #[test]
    fn report_as_json_string_is_accepted() {
        let raw = serde_json::to_string(&full_report()).unwrap();
        let out = compute_pattern_type_with_vector(
            &Value::String(raw),
            Some("Core 1 | Protection 4 | Symptom 2"),
        );
        assert_eq!(out["pattern_found"], true);
        assert_eq!(out["core_type"], "1");
    }

    #[test]
    fn unproven_gate_refuses_with_named_elements() {
        let mut report = full_report();
        report["e3"] = Value::Bool(false);
        let out =
            compute_pattern_type_with_vector(&report, Some("Core 5 | Protection 7 | Symptom 1"));
        assert_eq!(out["pattern_found"], false);
        assert_eq!(out["core_type"], "none");
        assert!(
            out["reason"].as_str().unwrap().contains("e3"),
            "отказ называет неподтверждённый элемент: {}",
            out["reason"]
        );
    }

    #[test]
    fn bool_without_text_is_not_proven() {
        let mut report = full_report();
        report["e2_text"] = json!("   ");
        let out =
            compute_pattern_type_with_vector(&report, Some("Core 5 | Protection 7 | Symptom 1"));
        assert_eq!(out["pattern_found"], false);
        assert!(out["reason"].as_str().unwrap().contains("e2"));
    }

    #[test]
    fn e4_does_not_gate_but_stays_in_report() {
        let mut report = full_report();
        report["e4"] = Value::Bool(false);
        report["e4_text"] = Value::Null;
        let out =
            compute_pattern_type_with_vector(&report, Some("Core 5 | Protection 7 | Symptom 1"));
        assert_eq!(out["pattern_found"], true, "e4 — опорный контекст, не гейт");
        assert_eq!(out["case_report"]["e4"], false);
    }

    #[test]
    fn e7_does_not_gate_but_stays_in_report() {
        let mut report = full_report();
        report["e7"] = Value::Bool(false);
        report["e7_text"] = Value::Null;
        let out =
            compute_pattern_type_with_vector(&report, Some("Core 5 | Protection 7 | Symptom 1"));
        assert_eq!(out["pattern_found"], true, "e7 — опорный контекст, не гейт");
        assert_eq!(out["core_ready"], true);
        assert_eq!(out["case_report"]["e7"], false);
    }

    #[test]
    fn has_situation_and_core_ready_track_prereqs() {
        let vector = "Core 5 | Protection 7 | Symptom 1";
        let mut no_situation = full_report();
        no_situation["e6"] = Value::Bool(false);
        let out = compute_pattern_type_with_vector(&no_situation, Some(vector));
        assert_eq!(out["has_situation"], false);
        assert_eq!(out["core_ready"], false);
        // e6 отсекается отдельным гейтом has_situation и не попадает в missing_defense_elements.
        assert_eq!(out["missing_defense_elements"], json!([]));

        let mut missing_defense = full_report();
        missing_defense["e5"] = Value::Bool(false);
        let out = compute_pattern_type_with_vector(&missing_defense, Some(vector));
        assert_eq!(out["has_situation"], true);
        assert_eq!(out["core_ready"], false);
        assert_eq!(out["missing_defense_elements"], json!(["e5"]));

        let mut ready = full_report();
        ready["e3"] = Value::Bool(false);
        ready["e7"] = Value::Bool(false);
        let out = compute_pattern_type_with_vector(&ready, Some(vector));
        assert_eq!(out["has_situation"], true);
        assert_eq!(out["core_ready"], true);
        assert_eq!(out["missing_defense_elements"], json!([]));
    }

    #[test]
    fn e6_state_blocks_somatic_and_missing_state() {
        let vector = "Core 5 | Protection 7 | Symptom 1";

        let mut somatic = full_report();
        somatic["e6_state"] = json!("somatic_only");
        let out = compute_pattern_type_with_vector(&somatic, Some(vector));
        assert_eq!(out["has_situation"], false);
        assert_eq!(out["core_ready"], false);
        assert_eq!(out["pattern_found"], false);
        assert_eq!(out["case_report"]["e6"], false);

        let mut none_state = full_report();
        none_state["e6_state"] = json!("none");
        let out = compute_pattern_type_with_vector(&none_state, Some(vector));
        assert_eq!(out["has_situation"], false);

        let mut missing_state = full_report();
        missing_state.as_object_mut().unwrap().remove("e6_state");
        let out = compute_pattern_type_with_vector(&missing_state, Some(vector));
        assert_eq!(out["has_situation"], false);

        let mut empty_text = full_report();
        empty_text["e6_text"] = json!("   ");
        let out = compute_pattern_type_with_vector(&empty_text, Some(vector));
        assert_eq!(out["has_situation"], false);

        let mut missing_def = full_report();
        missing_def["e5"] = Value::Bool(false);
        missing_def["e8"] = Value::Bool(false);
        let out = compute_pattern_type_with_vector(&missing_def, Some(vector));
        assert_eq!(out["missing_defense_elements_text"], "e5, e8");
    }

    #[test]
    fn read_sections_core_only_without_other_floors() {
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        let out = read_pattern_sections(
            &json!({
                "file": "psychotherapist/database/inner_9_patterns_by_gifts.md",
                "core": "5"
            })
            .to_string(),
            &agents,
        )
        .expect("чтение только ядра");
        assert_eq!(out["core"], 5);
        assert!(out["floor1"].is_null());
        assert!(out["floor0"].is_null());
        assert_eq!(out["content"], out["core_content"]);
    }

    #[test]
    fn none_vector_and_garbage_are_refusals() {
        let out = compute_pattern_type_with_vector(&full_report(), Some("none"));
        assert_eq!(out["pattern_found"], false);
        assert!(out["reason"].as_str().unwrap().contains("не выбрал вектор"));

        let out = compute_pattern_type_with_vector(&full_report(), Some("мусор"));
        assert_eq!(out["pattern_found"], false);
        assert!(out["reason"].as_str().unwrap().contains("мусор вместо вектора"));
    }

    #[test]
    fn missing_vector_field_is_refusal() {
        let out = compute_pattern_type_with_vector(&full_report(), None);
        assert_eq!(out["pattern_found"], false);
        assert!(out["reason"].as_str().unwrap().contains("вектор не передан"));
    }

    #[test]
    fn vector_override_accepts_report_without_pattern_vector() {
        let args = json!({
            "report": full_report(),
            "vector": "Core 6 | Protection 3 | Symptom 9"
        })
        .to_string();
        let out = compute_pattern_tool(&args).expect("вызов с vector_override");
        assert_eq!(out["pattern_found"], true);
        assert_eq!(out["core_type"], "6");
        assert_eq!(out["floor1_type"], "3");
        assert_eq!(out["floor0_type"], "9");
        assert_eq!(out["case_report"]["core_type"], "6");
    }

    /// e3 выводится из каталога по id — в ответе compute_pattern только vector_1_e3.
    #[test]
    fn vector_e3_is_deterministic_from_catalog() {
        let args = json!({
            "report": full_report(),
            "vector": "Core 6 | Protection 3 | Symptom 9"
        })
        .to_string();
        let out = compute_pattern_tool(&args).expect("вызов с вектором");
        assert_eq!(out["pattern_found"], true);
        assert_eq!(
            out["vector_1_e3"],
            "страх остаться без опоры, быть преданным и погибнуть в одиночку"
        );
        let again = compute_pattern_tool(&args).expect("повторный вызов");
        assert_eq!(out["vector_1_e3"], again["vector_1_e3"]);
    }

    #[test]
    fn check_gates_without_vector_computes_has_situation_and_core_ready() {
        let mut report = full_report();
        report["e3"] = Value::Bool(false);
        report["e3_text"] = json!("");
        let out = compute_pattern_tool(&json!({ "report": report }).to_string())
            .expect("проверка гейтов без вектора");
        assert_eq!(out["has_situation"], true);
        assert_eq!(out["core_ready"], true);
        assert_eq!(out["pattern_found"], false);
    }

    #[test]
    fn non_object_signal_is_refusal_and_broken_string_too() {
        assert_eq!(
            compute_pattern_type_with_vector(&json!(42), Some("Core 5 | Protection 7 | Symptom 1"))
                ["pattern_found"],
            false
        );
        assert!(
            compute_pattern_type_with_vector(
                &Value::String("{oops".to_string()),
                Some("Core 5 | Protection 7 | Symptom 1")
            )["reason"]
                .as_str()
                .unwrap()
                .contains("не является валидным JSON")
        );
    }

    #[test]
    fn tool_door_requires_report_field() {
        assert!(compute_pattern_tool("").unwrap_err().contains("пустой вход"));
        assert!(compute_pattern_tool("{\"x\":1}").unwrap_err().contains("поле report обязательно"));
        let err = compute_pattern_tool(&json!({"report": {}, "vector": "none"}).to_string())
            .unwrap_err();
        assert!(err.contains("невалидный vector"), "{err}");
    }

    #[test]
    fn case_file_name_sanitizes_and_guards_reserved() {
        assert_eq!(case_file_name(5, "Страх/потери:данных"), "5тип - Страх потери данных.json");
        assert_eq!(case_file_name(9, "   "), "9тип - Без названия.json");
        assert_eq!(case_file_name(3, "con"), "3тип - Без названия.json");
        assert_eq!(case_file_name(3, "LPT1"), "3тип - Без названия.json");
        assert!(case_file_name(1, &"д".repeat(200)).chars().count() < 100);
    }

    #[test]
    fn pretty_json_keeps_canonical_key_order() {
        let case = CaseJson {
            target: "Мишень".to_string(),
            core_type: 5,
            floor1_type: 7,
            floor0_type: 1,
            elements: [
                Some("один".to_string()),
                None,
                None,
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        };
        let text = case.to_pretty_json();
        let keys: Vec<&str> = text
            .lines()
            .filter(|l| l.contains("\":"))
            .map(|l| l.trim_start().split('"').nth(1).unwrap_or(""))
            .collect();
        assert_eq!(
            keys,
            vec![
                "target", "core_type", "floor1_type", "floor0_type", "e1", "e2", "e3", "e4",
                "e5", "e6", "e7", "e8", "e9"
            ],
            "порядок ключей = эталон владельца:\n{text}"
        );
        assert!(text.contains("\"e2\": false"));
    }

    #[test]
    fn save_writes_case_and_is_idempotent() {
        let dir = std::env::temp_dir().join("king_orch_psycho_save");
        let _ = std::fs::remove_dir_all(&dir);
        let args = json!({
            "case": {
                "target": "Страх потери данных",
                "core_type": "5", "floor1_type": "7", "floor0_type": "1",
                "e1": "текст", "e2": false, "e3": false, "e4": false, "e5": false,
                "e6": false, "e7": false, "e8": false, "e9": false
            }
        })
        .to_string();
        let out = save_neurosis_case(&args, &dir).expect("сохранение");
        assert_eq!(out["file_name"], "5тип - Страх потери данных.json");
        assert_eq!(out["is_new"], true);
        let saved = out["saved_path"].as_str().unwrap();
        assert!(Path::new(saved).exists(), "файл обязан существовать");

        // Повтор с тем же содержимым — НЕ новая ревизия.
        let again = save_neurosis_case(&args, &dir).expect("повторное сохранение");
        assert_eq!(again["is_new"], false);
        assert_eq!(again["file_name"], out["file_name"]);

        // Другое содержимое — первая ревизия `(1)` (нумерация как в TS: 0 = база).
        let mut other: Value = serde_json::from_str(&args).unwrap();
        other["case"]["e1"] = json!("другой текст");
        let third = save_neurosis_case(&other.to_string(), &dir).expect("ревизия");
        assert_eq!(third["file_name"], "5тип - Страх потери данных (1).json");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_honest_refusals() {
        let dir = std::env::temp_dir().join("king_orch_psycho_save_err");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(save_neurosis_case("", &dir).unwrap_err().contains("пустой вход"));
        assert!(save_neurosis_case("{oops", &dir).unwrap_err().contains("не валидный JSON"));
        assert!(save_neurosis_case("{}", &dir).unwrap_err().contains("поле case обязательно"));
        let bad_target = json!({"case": {"target": "  ", "core_type": "5", "floor1_type": "7", "floor0_type": "1"}});
        assert!(save_neurosis_case(&bad_target.to_string(), &dir)
            .unwrap_err()
            .contains("непустая строка"));
        let bad_type = json!({"case": {"target": "м", "core_type": "0", "floor1_type": "7", "floor0_type": "1"}});
        assert!(save_neurosis_case(&bad_type.to_string(), &dir)
            .unwrap_err()
            .contains("вне диапазона 1..9"));
        let bad_e = json!({"case": {"target": "м", "core_type": "5", "floor1_type": "7", "floor0_type": "1", "e1": 42}});
        assert!(save_neurosis_case(&bad_e.to_string(), &dir)
            .unwrap_err()
            .contains("ожидался текст пользователя или false"));
    }

    #[test]
    fn import_without_files_is_not_an_error() {
        let out = import_neurosis_case(&json!({"files": ""}).to_string()).expect("нет вложений — норма");
        assert_eq!(out["imported_count"], 0);
        assert_eq!(out["imported_cases_text"], "");
    }

    #[test]
    fn import_reads_case_and_builds_block() {
        let dir = std::env::temp_dir().join("king_orch_psycho_import");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("case.json");
        std::fs::write(
            &file,
            serde_json::to_string(&json!({
                "target": "Мишень",
                "core_type": 6, "floor1_type": 3, "floor0_type": 9,
                "e1": "текст", "e2": false, "e3": false, "e4": false, "e5": false,
                "e6": false, "e7": false, "e8": false, "e9": false
            }))
            .unwrap(),
        )
        .unwrap();
        let catalog = json!([{ "file_name": "case.json", "file_path": file.display().to_string(), "origin": "history" }]);
        let out = import_neurosis_case(&json!({ "files": catalog.to_string() }).to_string())
            .expect("импорт");
        assert_eq!(out["imported_count"], 1);
        let text = out["imported_cases_text"].as_str().unwrap();
        assert!(text.contains("=== ИМПОРТИРОВАННЫЙ КЕЙС (из файла \"case.json\") ==="));
        assert!(text.contains("```neurosis_case"));
        assert!(text.contains("\"core_type\": 6"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_rejects_broken_catalog_and_non_case_file() {
        let err = import_neurosis_case(&json!({"files": "не json"}).to_string()).unwrap_err();
        assert!(err.contains("обязан быть JSON-массивом"), "{err}");
        let err = import_neurosis_case(&json!({"files": "{}"}).to_string()).unwrap_err();
        assert!(err.contains("обязан быть JSON-массивом"), "{err}");
        let err = import_neurosis_case(&json!({"files": "[{\"file_path\":\"\"}]"}).to_string()).unwrap_err();
        assert!(err.contains("непустой строкой"), "{err}");

        // Прикреплённый .json не-кейс — честная ошибка (решение владельца).
        let dir = std::env::temp_dir().join("king_orch_psycho_import_bad");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("not_case.json");
        std::fs::write(&file, "{\"foo\": 1}").unwrap();
        let catalog = json!([{ "file_name": "not_case.json", "file_path": file.display().to_string() }]);
        let err = import_neurosis_case(&json!({ "files": catalog.to_string() }).to_string())
            .unwrap_err();
        assert!(err.contains("target обязан быть непустой строкой"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_sections_walks_real_pattern_base() {
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        let out = read_pattern_sections(
            &json!({
                "file": "psychotherapist/database/inner_9_patterns_by_gifts.md",
                "core": "5", "floor1": "7", "floor0": "1"
            })
            .to_string(),
            &agents,
        )
        .expect("боевая база читается");
        let content = out["content"].as_str().unwrap();
        assert!(content.contains("=== ЭТАЖ -2 (ЯДРО — Триада Травмы; элементы 3, 6, 9) — лечебный паттерн: Тип 5 ==="));
        assert!(content.contains("=== ЭТАЖ -1 (элементы 2, 5, 8) — лечебный паттерн: Тип 7 ==="));
        assert!(content.contains("=== ЭТАЖ 0 (элементы 1, 4, 7) — лечебный паттерн: Тип 1 ==="));
        let core_only = out["core_content"].as_str().unwrap();
        assert!(core_only.contains("лечебный паттерн: Тип 5"));
        assert!(!core_only.contains("лечебный паттерн: Тип 7"));
        assert!(!core_only.contains("лечебный паттерн: Тип 1"));
        assert_eq!(out["core"], 5);
    }

    #[test]
    fn pattern_vectors_match_markdown_catalog() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agents/psychotherapist/database/conversions_patterns.md");
        let text = std::fs::read_to_string(&path).expect("каталог векторов читается");
        let re = regex::Regex::new(r"(?m)^- \*\*`(Core \d+ \| Protection \d+ \| Symptom \d+)`\*\*")
            .expect("константная регулярка");
        let md_vectors: Vec<&str> = re
            .captures_iter(&text)
            .map(|c| c.get(1).unwrap().as_str())
            .collect();
        let rust_vectors: Vec<&str> = PATTERN_VECTORS.iter().map(|(k, _, _)| *k).collect();
        assert_eq!(
            md_vectors, rust_vectors,
            "PATTERN_VECTORS и conversions_patterns.md обязаны совпадать"
        );
    }

    #[test]
    fn read_sections_refuses_bad_input_and_escapes_agents_root() {
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        let err = read_pattern_sections("{}", &agents).unwrap_err();
        assert!(err.contains("поле file обязательно"), "{err}");
        let err = read_pattern_sections(
            &json!({"file": "psychotherapist/database/inner_9_patterns_by_gifts.md", "core": 5, "floor1": "7", "floor0": "1"}).to_string(),
            &agents,
        )
        .unwrap_err();
        assert!(err.contains("обязан быть строкой-цифрой"), "{err}");
        let err = read_pattern_sections(
            &json!({"file": "../../../etc/passwd", "core": "1", "floor1": "1", "floor0": "1"}).to_string(),
            &agents,
        )
        .unwrap_err();
        assert!(err.contains("выходит за пределы agents/"), "{err}");
        let err = read_pattern_sections(
            &json!({"file": "no/such.md", "core": "1", "floor1": "1", "floor0": "1"}).to_string(),
            &agents,
        )
        .unwrap_err();
        assert!(err.contains("файл не найден"), "{err}");
    }
}
