//! 🎴 Нативные L4-тулы агента «Таро-мастер» — порт
//! `agents/tarot-master/tools/{draw_card_numbers,lookup_tarot_cards}.ts`.
//!
//! Контракт ноды сохранён дословно: вход — JSON-объект (как `Deno.args[0]`),
//! выход — ТОЛЬКО JSON-объект (как stdout скрипта), ошибки — честный текст,
//! который движок превращает в ошибку ноды (в TS это был `exit(1)`).

use serde_json::{json, Value};

/// Порт `POSITIONS_ONE` / `POSITIONS_THREE` — константа бизнес-логики тула.
const POSITIONS_ONE: [&str; 1] = ["совет"];
const POSITIONS_THREE: [&str; 3] = ["прошлое", "настоящее", "перспектива"];

/// JS-`typeof` для честных сообщений об ошибке (порт текстов TS).
fn js_typeof(value: &Value) -> &'static str {
    match value {
        Value::Null => "object",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) | Value::Object(_) => "object",
    }
}

/// Порт `raw.slice(0, 100)` + сообщение о невалидном JSON.
/// Общий разбор входа: непустая строка → JSON-объект.
fn parse_input_object(raw: &str, fields_hint: &str) -> Result<Value, String> {
    if raw.trim().is_empty() {
        return Err(format!(
            "пустой вход: ожидался JSON-объект с {fields_hint}"
        ));
    }
    let parsed: Value = serde_json::from_str(raw).map_err(|_| {
        format!(
            "вход не является валидным JSON: {}",
            raw.chars().take(100).collect::<String>()
        )
    })?;
    match &parsed {
        Value::Object(_) => Ok(parsed),
        _ => Err(format!("вход обязан быть JSON-объектом с {fields_hint}")),
    }
}

/// Порт `normalizeCount`: значения от движка приходят строками.
fn normalize_count(value: Option<&Value>) -> Result<usize, String> {
    let raw = match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    let parsed: f64 = raw.trim().parse().map_err(|_| {
        format!("count должен быть целым числом, получено: {raw}")
    })?;
    if parsed.fract() != 0.0 || !parsed.is_finite() {
        return Err(format!("count должен быть целым числом, получено: {raw}"));
    }
    let count = parsed as i64;
    if !(1..=3).contains(&count) {
        return Err(format!(
            "count должен быть в диапазоне 1..3, получено: {count}"
        ));
    }
    Ok(count as usize)
}

/// Fisher-Yates — порт `drawUniqueNumbers` (колода 0..77, берём первые `count`).
fn draw_unique_numbers(total: usize, count: usize, rng: &mut impl rand::Rng) -> Vec<usize> {
    let mut pool: Vec<usize> = (0..total).collect();
    for i in (1..pool.len()).rev() {
        let j = rng.gen_range(0..=i);
        pool.swap(i, j);
    }
    pool.truncate(count);
    pool
}

/// Порт `drawOrientations`: ориентация — часть случайного расклада (традиция RWS).
fn draw_orientations(count: usize, rng: &mut impl rand::Rng) -> Vec<String> {
    (0..count)
        .map(|_| {
            if rng.gen_bool(0.5) {
                "upright".to_string()
            } else {
                "reversed".to_string()
            }
        })
        .collect()
}

/// `draw_card_numbers`: `{"count": N}` → `{count, numbers, orientations}`.
pub fn draw_card_numbers_with_rng(args_json: &str, rng: &mut impl rand::Rng) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полем count")?;
    let count = normalize_count(parsed.get("count"))?;
    let numbers = draw_unique_numbers(78, count, rng);
    let orientations = draw_orientations(count, rng);
    Ok(json!({
        "count": count,
        "numbers": numbers,
        "orientations": orientations,
    }))
}

/// Живой вход тула (энтропия из ОС).
pub fn draw_card_numbers(args_json: &str) -> Result<Value, String> {
    let mut rng = rand::thread_rng();
    draw_card_numbers_with_rng(args_json, &mut rng)
}

/// Принимает и строку-JSON-массив (как её сериализует движок), и настоящий массив.
fn normalize_array_field(value: Option<&Value>, field_name: &str) -> Result<Vec<Value>, String> {
    let candidate: Value = match value {
        None => Value::Null,
        Some(Value::String(s)) => serde_json::from_str(s).map_err(|_| {
            format!(
                "поле {field_name}: строка не является JSON-массивом: {}",
                s.chars().take(100).collect::<String>()
            )
        })?,
        Some(other) => other.clone(),
    };
    match candidate {
        Value::Array(items) => Ok(items),
        other => Err(format!(
            "поле {field_name} обязано быть массивом, получено: {}",
            js_typeof(&other)
        )),
    }
}

fn normalize_numbers(raw: &[Value]) -> Result<Vec<i64>, String> {
    raw.iter()
        .enumerate()
        .map(|(i, v)| {
            let as_num = match v {
                Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
                Value::String(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
                _ => f64::NAN,
            };
            let text = match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            if !as_num.is_finite() || as_num.fract() != 0.0 || !(0.0..=77.0).contains(&as_num) {
                return Err(format!(
                    "numbers[{i}] должен быть целым числом 0..77, получено: {text}"
                ));
            }
            Ok(as_num as i64)
        })
        .collect()
}

fn normalize_orientations(raw: &[Value]) -> Result<Vec<String>, String> {
    raw.iter()
        .enumerate()
        .map(|(i, v)| {
            let s = match v {
                Value::String(s) => s.clone(),
                Value::Null => "null".to_string(),
                other => other.to_string(),
            };
            if s != "upright" && s != "reversed" {
                return Err(format!(
                    "orientations[{i}] должен быть \"upright\" или \"reversed\", получено: \"{s}\""
                ));
            }
            Ok(s)
        })
        .collect()
}

fn positions_for(count: usize) -> Result<Vec<&'static str>, String> {
    match count {
        1 => Ok(POSITIONS_ONE.to_vec()),
        3 => Ok(POSITIONS_THREE.to_vec()),
        other => Err(format!("count должен быть 1 или 3, получено: {other}")),
    }
}

/// Разбор `cards.json` в мапу «номер → запись» (SSOT карт, дублировать список запрещено).
pub fn load_manifest(text: &str) -> Result<std::collections::BTreeMap<i64, Value>, String> {
    let cards: Value = serde_json::from_str(text)
        .map_err(|e| format!("cards.json повреждён: не JSON ({e})"))?;
    let Some(items) = cards.as_array() else {
        return Err("cards.json повреждён: ожидался массив".to_string());
    };
    if items.len() != 78 {
        return Err(format!(
            "cards.json повреждён: ожидалось 78 записей, получено {}",
            items.len()
        ));
    }
    let mut by_number = std::collections::BTreeMap::new();
    for card in items {
        let number = card.get("number").and_then(|n| n.as_i64());
        let Some(number) = number else {
            return Err(format!(
                "cards.json повреждён: некорректный или дублирующийся number: {}",
                card.get("number").unwrap_or(&Value::Null)
            ));
        };
        if by_number.contains_key(&number) {
            return Err(format!(
                "cards.json повреждён: некорректный или дублирующийся number: {number}"
            ));
        }
        by_number.insert(number, card.clone());
    }
    Ok(by_number)
}

/// `lookup_tarot_cards`: номера + ориентации → карты с полями манифеста.
pub fn lookup_tarot_cards(args_json: &str, manifest_text: &str) -> Result<Value, String> {
    let parsed = parse_input_object(args_json, "полями numbers и orientations")?;
    let numbers = normalize_numbers(&normalize_array_field(parsed.get("numbers"), "numbers")?)?;
    let orientations =
        normalize_orientations(&normalize_array_field(parsed.get("orientations"), "orientations")?)?;
    if numbers.len() != orientations.len() {
        return Err(format!(
            "длины numbers ({}) и orientations ({}) не совпадают",
            numbers.len(),
            orientations.len()
        ));
    }
    if numbers.is_empty() || numbers.len() > 3 {
        return Err(format!(
            "count должен быть в диапазоне 1..3, получено: {}",
            numbers.len()
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for n in &numbers {
        if !seen.insert(*n) {
            return Err(format!("дублирующийся номер карты: {n}"));
        }
    }

    let manifest = load_manifest(manifest_text)?;
    let mut cards: Vec<Value> = Vec::with_capacity(numbers.len());
    for (i, number) in numbers.iter().enumerate() {
        let card = manifest
            .get(number)
            .ok_or_else(|| format!("карта с номером {number} не найдена в manifest"))?;
        let mut card = card.clone();
        if let Value::Object(map) = &mut card {
            map.insert(
                "orientation".to_string(),
                Value::String(orientations[i].clone()),
            );
        }
        cards.push(card);
    }

    Ok(json!({
        "count": numbers.len(),
        "positions": positions_for(numbers.len())?,
        "cards": cards,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    fn rng() -> rand::rngs::StdRng {
        rand::rngs::StdRng::seed_from_u64(42)
    }

    #[test]
    fn draw_returns_unique_numbers_in_range() {
        for count in 1..=3usize {
            let out = draw_card_numbers_with_rng(&format!("{{\"count\": \"{count}\"}}"), &mut rng())
                .expect("валидный вход");
            let numbers: Vec<i64> = out["numbers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_i64().unwrap())
                .collect();
            assert_eq!(numbers.len(), count);
            let unique: std::collections::BTreeSet<i64> = numbers.iter().copied().collect();
            assert_eq!(unique.len(), count, "номера обязаны быть уникальны");
            assert!(numbers.iter().all(|n| (0..78).contains(n)));
            let orientations = out["orientations"].as_array().unwrap();
            assert_eq!(orientations.len(), count);
            for o in orientations {
                let s = o.as_str().unwrap();
                assert!(s == "upright" || s == "reversed", "ориентация: {s}");
            }
        }
    }

    #[test]
    fn draw_is_deterministic_with_seeded_rng() {
        let a = draw_card_numbers_with_rng("{\"count\": \"3\"}", &mut rng()).unwrap();
        let b = draw_card_numbers_with_rng("{\"count\": \"3\"}", &mut rng()).unwrap();
        assert_eq!(a, b, "один и тот же сид — один и тот же расклад");
    }

    #[test]
    fn draw_rejects_bad_input_like_ts() {
        assert!(draw_card_numbers("").unwrap_err().contains("пустой вход"));
        assert!(draw_card_numbers("   ").unwrap_err().contains("пустой вход"));
        assert!(draw_card_numbers("{oops")
            .unwrap_err()
            .contains("не является валидным JSON"));
        assert!(draw_card_numbers("[1,2]")
            .unwrap_err()
            .contains("обязан быть JSON-объектом"));
        assert!(draw_card_numbers("{\"count\": \"0\"}")
            .unwrap_err()
            .contains("в диапазоне 1..3"));
        assert!(draw_card_numbers("{\"count\": \"4\"}")
            .unwrap_err()
            .contains("в диапазоне 1..3"));
        assert!(draw_card_numbers("{\"count\": \"много\"}")
            .unwrap_err()
            .contains("целым числом"));
        assert!(draw_card_numbers("{\"count\": \"2.5\"}")
            .unwrap_err()
            .contains("целым числом"));
    }

    #[test]
    fn lookup_accepts_string_form_arrays() {
        // Движок сериализует массивы СТРОКАМИ — контракт, проверенный тестом TS.
        let cards = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../agents/tarot-master/database/cards.json"),
        )
        .expect("cards.json в дереве репозитория");
        let out = lookup_tarot_cards(
            "{\"numbers\": \"[3,21,57]\", \"orientations\": \"[\\\"upright\\\",\\\"reversed\\\",\\\"upright\\\"]\"}",
            &cards,
        )
        .expect("валидный вход");
        assert_eq!(out["count"], 3);
        assert_eq!(out["positions"][0], "прошлое");
        assert_eq!(out["positions"][2], "перспектива");
        let arr = out["cards"].as_array().unwrap();
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0]["number"], 3);
        assert_eq!(arr[0]["orientation"], "upright");
        assert_eq!(arr[1]["orientation"], "reversed");
        // Поля манифеста сохранены (иначе не соберутся вложения image_file).
        for key in ["id", "number", "name_en", "name_ru", "arcana", "rank", "image_file"] {
            assert!(arr[0].get(key).is_some(), "поле {key} обязано быть в карте");
        }
    }

    #[test]
    fn lookup_real_arrays_also_accepted() {
        let cards = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../agents/tarot-master/database/cards.json"),
        )
        .unwrap();
        let out = lookup_tarot_cards(
            "{\"numbers\": [0], \"orientations\": [\"reversed\"]}",
            &cards,
        )
        .expect("настоящие массивы тоже принимаются");
        assert_eq!(out["positions"][0], "совет");
        assert_eq!(out["cards"][0]["orientation"], "reversed");
    }

    #[test]
    fn lookup_rejects_like_ts() {
        let cards = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../agents/tarot-master/database/cards.json"),
        )
        .unwrap();
        let err = lookup_tarot_cards("{\"numbers\": \"[1,1]\", \"orientations\": \"[\\\"upright\\\",\\\"upright\\\"]\"}", &cards).unwrap_err();
        assert!(err.contains("дублирующийся номер карты: 1"), "{err}");
        let err = lookup_tarot_cards("{\"numbers\": \"[78]\", \"orientations\": \"[\\\"upright\\\"]\"}", &cards).unwrap_err();
        assert!(err.contains("целым числом 0..77"), "{err}");
        let err = lookup_tarot_cards("{\"numbers\": \"[1]\", \"orientations\": \"[\\\"sideways\\\"]\"}", &cards).unwrap_err();
        assert!(
            err.contains(r#"должен быть "upright" или "reversed""#),
            "{err}"
        );
        let err = lookup_tarot_cards("{\"numbers\": \"[1,2]\", \"orientations\": \"[\\\"upright\\\"]\"}", &cards).unwrap_err();
        assert!(err.contains("не совпадают"), "{err}");
        let err = lookup_tarot_cards("{\"numbers\": 5, \"orientations\": \"[\\\"upright\\\"]\"}", &cards).unwrap_err();
        assert!(err.contains("обязано быть массивом, получено: number"), "{err}");
        let err = lookup_tarot_cards("{\"numbers\": \"не json\", \"orientations\": \"[]\"}", &cards).unwrap_err();
        assert!(err.contains("не является JSON-массивом"), "{err}");
    }

    #[test]
    fn lookup_rejects_broken_manifest() {
        let err = lookup_tarot_cards("{\"numbers\": \"[1]\", \"orientations\": \"[\\\"upright\\\"]\"}", "[]")
            .unwrap_err();
        assert!(err.contains("ожидалось 78 записей"), "{err}");
        let err = lookup_tarot_cards(
            "{\"numbers\": \"[1]\", \"orientations\": \"[\\\"upright\\\"]\"}",
            "[{\"number\": 1},{\"number\": 1}]",
        )
        .unwrap_err();
        assert!(err.contains("повреждён"), "{err}");
    }

    #[test]
    fn manifest_gate_reads_production_cards() {
        // Гейт на боевой файл: 78 карт, номера 0..77 без дыр и дублей.
        let cards = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../agents/tarot-master/database/cards.json"),
        )
        .expect("боевой cards.json");
        let manifest = load_manifest(&cards).expect("манифест валиден");
        assert_eq!(manifest.len(), 78);
        for n in 0..78 {
            assert!(manifest.contains_key(&n), "нет карты с номером {n}");
        }
    }
}
