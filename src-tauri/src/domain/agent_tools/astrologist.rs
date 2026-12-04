//! 🔮 Нативные L4-тулы агента «Астролог» — порт
//! `agents/astrologist/tools/{find_jhd_attachment,calc_chart,build_knowledge}.ts`.
//!
//! Контракт ноды сохранён дословно: вход — JSON-строка (как `Deno.args[0]`),
//! выход — JSON-объект (как stdout скрипта), ошибка — честный текст, который
//! движок превращает в ошибку ноды (в TS это был `exit(1)`).
//!
//! Расчёты здесь НЕ дублируются: всё живёт в L1-ядре `astro-tools` (SSOT,
//! `cross-app-plugins/tools/astro-tools`). Этот модуль — только склейка:
//! разбор аргументов, чтение файла `.jhd`, пути к базе знаний.

use std::path::Path;

use serde_json::Value;

use astro_tools::chart::{calc_chart, DEFAULT_KARAKA_SCHEME, DRIK};
use astro_tools::jhd::parse_jhd;

/// Порт `const jhdPath = (args.jhd_path ?? "").trim()`.
fn jhd_path_arg(args: &Value) -> Result<String, String> {
    let raw = args
        .get("jhd_path")
        .map(|v| match v {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            // `??` в TS пропускает только null/undefined; число дало бы "5".
            other => other.to_string().trim_matches('"').to_string(),
        })
        .unwrap_or_default();
    let trimmed = raw.trim().to_string();
    if trimmed.is_empty() {
        return Err("аргумент jhd_path пуст — путь к файлу .jhd обязателен".to_string());
    }
    Ok(trimmed)
}

/// `calc_chart` — расчёт карты из файла `.jhd` + текущие транзиты.
pub fn calc_chart_tool(args_json: &str, now_ms: i64) -> Result<Value, String> {
    let args: Value = serde_json::from_str(args_json).map_err(|_| {
        format!(
            "аргументы не JSON: {}",
            args_json.chars().take(120).collect::<String>()
        )
    })?;
    let jhd_path = jhd_path_arg(&args)?;

    let content = std::fs::read_to_string(&jhd_path)
        .map_err(|e| format!("не удалось прочитать файл {jhd_path}: {e}"))?;
    let input = parse_jhd(&content).map_err(|e| format!("файл {jhd_path} не разобран: {e}"))?;

    calc_chart(&input, DRIK, DEFAULT_KARAKA_SCHEME, now_ms)
}

/// `build_knowledge` — досье из базы знаний под карту и вопрос.
/// База знаний лежит в `workflow_dir/../database` (как `../database/` от папки
/// тула в TS). `tz_offset_minutes` — сдвиг зоны отображения дат.
pub fn build_knowledge_tool(
    args_json: &str,
    workflow_dir: &Path,
    tz_offset_minutes: i64,
) -> Result<Value, String> {
    let args: Value = serde_json::from_str(args_json).map_err(|_| {
        format!(
            "аргументы не JSON: {}",
            args_json.chars().take(120).collect::<String>()
        )
    })?;
    let database_dir = workflow_dir.join("..").join("database");
    astro_tools::knowledge::build_knowledge(&args, &database_dir, tz_offset_minutes)
}

/// `find_jhd_attachment` — поиск `.jhd` среди вложений пользователя.
/// `found=false` — НЕ ошибка: маршрутизацию делает `condition_check` графа.
pub fn find_jhd_attachment_tool(args_json: &str) -> Result<Value, String> {
    let args: Value = serde_json::from_str(args_json).map_err(|_| {
        format!(
            "аргументы не JSON: {}",
            args_json.chars().take(120).collect::<String>()
        )
    })?;
    astro_tools::find_jhd::find_jhd_attachment(&args)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 2026-01-01T00:00:00Z — фиксированный «сейчас» для детерминизма.
    const FIXED_NOW_MS: i64 = 1_767_225_600_000;

    /// Минимальный валидный `.jhd`: 1985-12-04 08:30 +3, Москва.
    const SAMPLE_JHD: &str = "12\n4\n1985\n8.30\n3.0\n37.35\n55.45\n0\n\n\n\n\nMoscow\nRussia\n";

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("king_orch_astro_{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("каталог теста создаётся");
        dir
    }

    #[test]
    fn empty_jhd_path_is_honest_error() {
        let err = calc_chart_tool("{\"jhd_path\": \"   \"}", FIXED_NOW_MS).unwrap_err();
        assert!(err.contains("jhd_path пуст"), "{err}");
        let err = calc_chart_tool("{}", FIXED_NOW_MS).unwrap_err();
        assert!(err.contains("jhd_path пуст"), "{err}");
    }

    #[test]
    fn bad_args_json_is_honest_error() {
        let err = calc_chart_tool("не json", FIXED_NOW_MS).unwrap_err();
        assert!(err.contains("аргументы не JSON"), "{err}");
    }

    #[test]
    fn missing_file_is_honest_error() {
        let err = calc_chart_tool(
            &json!({ "jhd_path": "C:/nope/absent.jhd" }).to_string(),
            FIXED_NOW_MS,
        )
        .unwrap_err();
        assert!(err.contains("не удалось прочитать файл"), "{err}");
    }

    #[test]
    fn calc_chart_runs_from_real_jhd_file() {
        let dir = temp_dir("calc");
        let path = dir.join("natal.jhd");
        std::fs::write(&path, SAMPLE_JHD).expect("файл записан");
        let out = calc_chart_tool(
            &json!({ "jhd_path": path.to_string_lossy() }).to_string(),
            FIXED_NOW_MS,
        )
        .expect("карта посчитана");
        assert_eq!(out["tool"], "calc_chart");
        assert_eq!(out["planets"].as_array().unwrap().len(), 9);
        assert_eq!(out["houses_d1"].as_array().unwrap().len(), 12);
        assert_eq!(out["houses_d9"].as_array().unwrap().len(), 12);
        assert!(!out["lagna"]["sign"].as_str().unwrap().is_empty());
        assert_eq!(out["transits"]["grahas"].as_array().unwrap().len(), 9);
        // JSON-справочник уходит в промпт `interpret` — ключевые блоки обязаны быть.
        for key in ["birth", "system", "ayanamsha", "chara_karakas", "dasha"] {
            assert!(!out[key].is_null(), "в выходе нет блока {key}: {out}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_jhd_through_adapter_returns_not_found_without_error() {
        let out = find_jhd_attachment_tool("{\"attachments\": \"[]\"}").expect("не ошибка");
        assert_eq!(out["found"], false);
    }

    /// Карта из 9 грах с полным покрытием 12 домов — проходит валидацию
    /// `lord_placements`, чтобы тест дошёл именно до чтения базы знаний.
    fn valid_planets() -> Value {
        json!([
            {"name":"Солнце","house_d1":1,"dignity":"exalted","ruled_houses_d1":[5]},
            {"name":"Луна","house_d1":4,"dignity":"neutral","ruled_houses_d1":[4]},
            {"name":"Марс","house_d1":7,"dignity":"own_sign","ruled_houses_d1":[1,8]},
            {"name":"Меркурий","house_d1":2,"dignity":"neutral","ruled_houses_d1":[3,6]},
            {"name":"Юпитер","house_d1":5,"dignity":"neutral","ruled_houses_d1":[9,12]},
            {"name":"Венера","house_d1":10,"dignity":"exalted","ruled_houses_d1":[2,7]},
            {"name":"Сатурн","house_d1":11,"dignity":"neutral","ruled_houses_d1":[10,11]},
            {"name":"Раху","house_d1":3,"dignity":null,"ruled_houses_d1":null},
            {"name":"Кету","house_d1":9,"dignity":null,"ruled_houses_d1":null}
        ])
    }

    #[test]
    fn build_knowledge_requires_database_dir() {
        let dir = temp_dir("no_db");
        // database/ отсутствует → честная ошибка чтения файла, а не паника.
        let args = json!({
            "lagna": json!({"sign": "Стрелец"}).to_string(),
            "planets": valid_planets().to_string(),
            "dasha": json!({}).to_string(),
            "transits": json!({"grahas": []}).to_string(),
            "topic": "general",
        });
        let err = build_knowledge_tool(&args.to_string(), &dir.join("transitions"), 0).unwrap_err();
        assert!(err.contains("файл базы знаний database/"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_knowledge_validates_planets_before_reading_files() {
        // Порядок как в эталоне: lordPlacements/toDetect* идут ДО чтения БЗ.
        let dir = temp_dir("no_planets");
        let args = json!({
            "lagna": json!({"sign": "Стрелец"}).to_string(),
            "planets": json!([]).to_string(),
            "dasha": json!({}).to_string(),
            "transits": json!({"grahas": []}).to_string(),
            "topic": "general",
        });
        let err = build_knowledge_tool(&args.to_string(), &dir.join("transitions"), 0).unwrap_err();
        assert!(err.contains("7 грах-управителей"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Сквозная проба на БОЕВОМ графе астролога: три ноды объявлены нативными,
    /// `.jhd` пишется во временную папку, база знаний — боевая.
    #[test]
    fn real_astrologist_graph_runs_end_to_end_natively() {
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        let graph = agents.join("astrologist/transitions/astrologist.yaml");
        let text = std::fs::read_to_string(&graph).expect("боевой граф астролога читается");
        let workflow: crate::domain::workflow_engine::parser::WorkflowDef =
            serde_yaml::from_str(&text).expect("граф — валидный YAML");

        let mut names: Vec<&str> = workflow
            .nodes
            .iter()
            .filter_map(|n| n.native_tool.as_deref())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            vec!["build_knowledge", "calc_chart", "find_jhd_attachment"],
            "в графе астролога объявлены ровно три нативных тула"
        );
        for name in &names {
            assert!(
                crate::domain::agent_tools::exists(name),
                "имя '{name}' обязано быть в реестре"
            );
        }

        let dir = temp_dir("e2e");
        let jhd = dir.join("natal.jhd");
        std::fs::write(&jhd, SAMPLE_JHD).expect("файл записан");

        // 1) Поиск вложения: движок передаёт args как JSON-строку, вложения — строкой.
        let attachments = json!([{
            "file_name": "natal.jhd",
            "file_path": jhd.to_string_lossy(),
            "origin": "current",
        }])
        .to_string();
        let found = find_jhd_attachment_tool(&json!({ "attachments": attachments }).to_string())
            .expect("поиск исполнен");
        assert_eq!(found["found"], true);

        // 2) Карта по найденному пути.
        let chart = calc_chart_tool(
            &json!({ "jhd_path": found["path"] }).to_string(),
            FIXED_NOW_MS,
        )
        .expect("карта посчитана");
        assert_eq!(chart["tool"], "calc_chart");

        // 3) Досье — входы как их даёт граф (каждое значение — строка-JSON).
        let args = json!({
            "lagna": chart["lagna"].to_string(),
            "topic": "general",
            "planets": chart["planets"].to_string(),
            "transits": chart["transits"].to_string(),
            "dasha": chart["dasha"].to_string(),
        })
        .to_string();
        let knowledge = build_knowledge_tool(&args, graph.parent().unwrap(), 180)
            .expect("досье собрано");
        let text = knowledge["text"].as_str().expect("текст досье");
        assert!(text.contains("=== СВОДКА ИСТИННОЙ КАРТЫ НА СЕЙЧАС"), "{text}");
        assert!(text.contains("=== ФУНКЦИОНАЛЬНАЯ ПРИРОДА ГРАХ ДЛЯ ЛАГНЫ"), "{text}");
        assert!(text.contains("=== УПРАВИТЕЛИ ДОМОВ В ДОМАХ"), "{text}");
        assert!(text.contains("=== ЙОГИ ЭТОЙ КАРТЫ"), "{text}");
        assert!(text.contains("=== ТРАНЗИТЫ GOCHARA"), "{text}");
        assert!(text.contains("=== ПРАВИЛА ПЕРИОДОВ ДАШ"), "{text}");
        assert!(text.contains("=== ПРАВИЛА ТЕМЫ ВОПРОСА: general ==="), "{text}");
        // Сводка не врёт про отсутствие транзитов (исправленное расхождение с TS).
        assert!(text.contains("Транзиты сейчас (дома от лагны):"), "{text}");
        assert_eq!(knowledge["sections"].as_u64().unwrap() >= 12, true);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
