//! 🧩 Нативные L4-тулы агентов (порт `agents/*/tools/*.ts` на Rust).
//!
//! Нода графа `custom_tool_call` исполняет тул В ПРОЦЕССЕ хоста: внешний
//! рантайм не запускается, ничего не скачивается. Контракт сохранён от
//! прежнего Deno-пути: на вход JSON-строка (как `Deno.args[0]`), на выходе
//! JSON-объект (как stdout скрипта), ошибка — текст (в TS это был `exit(1)`:
//! движок превращал ненулевой код в ошибку ноды).
//!
//! Реестр [`NATIVE_TOOLS`] — SSOT имён: граф объявляет `native_tool: <имя>`,
//! загрузчик проверяет, что имя есть в реестре (`editor_fidelity`), поэтому
//! опечатка ловится до запуска, а не в рантайме.

pub mod astrologist;
pub mod audio_gen;
pub mod psycho;
pub mod psycho_v2;
pub mod tarot;

use std::path::{Path, PathBuf};

use crate::infra::ChatMessage;
use serde_json::Value;
// `json!` нужен только тестам (фикстуры отчёта психотерапевта).
#[cfg(test)]
use serde_json::json;

/// Имена нативных тулов. Новый порт = новая строка здесь + модуль рядом.
pub const NATIVE_TOOLS: [&str; 16] = [
    // Таро-мастер
    "draw_card_numbers",
    "lookup_tarot_cards",
    // Психотерапевт
    "compute_pattern_type",
    "read_pattern_sections",
    "save_neurosis_case",
    "import_neurosis_case",
    // Психотерапевт 2.0 (28.12.2026, ТЗ спеца)
    "psycho_v2_ngm_side",
    "psycho_v2_load_state",
    "psycho_v2_prepare_verify",
    "psycho_v2_commit_state",
    "psycho_v2_read_stage_card",
    // Астролог
    "find_jhd_attachment",
    "calc_chart",
    "build_knowledge",
    // Музыкальная студия
    "save_song_score",
    "import_song_score",
];

pub fn exists(name: &str) -> bool {
    NATIVE_TOOLS.contains(&name)
}

/// Список имён для диагностики редактора («доступны: …»).
pub fn known_tools() -> Vec<&'static str> {
    NATIVE_TOOLS.to_vec()
}

/// Контекст нативного тула. Пути — те же, что движок передавал Deno-скрипту:
/// папка графа (база относительных путей данных), корень `agents/`
/// (для `read_pattern_sections`, где база задаётся от корня) и каталог записи
/// (`KO_TOOL_WRITE_DIR` в TS-версии). `signals_history` — signal-сообщения
/// сессии в хронологическом порядке (SSOT-replay psycho_v2, 28.12.2026):
/// карточка кейса 2.0 восстанавливается replay'ем этих сообщений, отдельного
/// файла состояния на диске нет.
pub struct NativeToolCtx<'a> {
    pub workflow_dir: &'a Path,
    pub agents_dir: &'a Path,
    pub tool_write_dir: &'a Path,
    pub signals_history: Vec<&'a ChatMessage>,
}

/// Исполнить нативный тул по имени. `Err` — честная причина (движок покажет её
/// как ошибку ноды, ровно как текст stderr Deno-скрипта).
pub fn run(name: &str, args_json: &str, ctx: &NativeToolCtx) -> Result<Value, String> {
    let started = std::time::Instant::now();
    let result = match name {
        // ─── Таро-мастер ───
        "draw_card_numbers" => tarot::draw_card_numbers(args_json),
        "lookup_tarot_cards" => {
            let path = cards_manifest_path(ctx.workflow_dir);
            std::fs::read_to_string(&path)
                .map_err(|e| format!("не удалось прочитать {}: {e}", path.display()))
                .and_then(|text| tarot::lookup_tarot_cards(args_json, &text))
        }
        // ─── Психотерапевт ───
        "compute_pattern_type" => psycho::compute_pattern_tool(args_json),
        "read_pattern_sections" => psycho::read_pattern_sections(args_json, ctx.agents_dir),
        "save_neurosis_case" => psycho::save_neurosis_case(args_json, ctx.tool_write_dir),
        "import_neurosis_case" => psycho::import_neurosis_case(args_json),
        // ─── Психотерапевт 2.0 (28.12.2026, ТЗ спеца) ───
        "psycho_v2_ngm_side" => psycho_v2::ngm_side(args_json),
        "psycho_v2_load_state" => psycho_v2::load_state(args_json, &ctx.signals_history),
        "psycho_v2_prepare_verify" => psycho_v2::prepare_verify(args_json),
        "psycho_v2_commit_state" => psycho_v2::commit_state(args_json),
        "psycho_v2_read_stage_card" => psycho_v2::read_stage_card(args_json, ctx.agents_dir),
        // ─── Астролог ───
        "find_jhd_attachment" => astrologist::find_jhd_attachment_tool(args_json),
        "calc_chart" => {
            let now_ms = chrono::Utc::now().timestamp_millis();
            astrologist::calc_chart_tool(args_json, now_ms)
        }
        "build_knowledge" => {
            // Зона отображения дат — зона машины пользователя (в TS
            // `-new Date().getTimezoneOffset()`); знак тот же: UTC+2 → +120.
            let tz_offset_minutes = local_offset_minutes();
            astrologist::build_knowledge_tool(args_json, ctx.workflow_dir, tz_offset_minutes)
        }
        // ─── Музыкальная студия ───
        "save_song_score" => audio_gen::save_song_score(args_json, ctx.tool_write_dir),
        "import_song_score" => audio_gen::import_song_score(args_json),
        other => Err(format!(
            "нативного тула с именем '{other}' нет в реестре (доступны: {})",
            NATIVE_TOOLS.join(", ")
        )),
    };
    match result {
        Ok(output) => {
            log::debug!(
                "[agent_tool:{name}] готов за {} мс",
                started.elapsed().as_millis()
            );
            Ok(output)
        }
        // Порт stderr-строки TS: `console.error("<tool>: <msg>")`.
        Err(message) => Err(format!("{name}: {message}")),
    }
}

/// `../database/cards.json` от папки графа — те же относительные пути, что в TS
/// (`new URL("../database/cards.json", import.meta.url)` от `tools/<файл>.ts`).
fn cards_manifest_path(workflow_dir: &Path) -> PathBuf {
    workflow_dir.join("..").join("database").join("cards.json")
}

/// Сдвиг локальной зоны от UTC в минутах (UTC+2 → +120) — эквивалент
/// `-new Date().getTimezoneOffset()` эталона.
fn local_offset_minutes() -> i64 {
    chrono::Local::now().offset().local_minus_utc() as i64 / 60
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Контекст для тестов: пути-заглушки там, где тул их не читает.
    fn test_ctx(workflow_dir: &Path) -> NativeToolCtx<'_> {
        NativeToolCtx {
            workflow_dir,
            agents_dir: Path::new("."),
            tool_write_dir: Path::new("."),
            signals_history: Vec::new(),
        }
    }

    #[test]
    fn registry_knows_ported_tools() {
        assert!(exists("draw_card_numbers"));
        assert!(exists("lookup_tarot_cards"));
        assert!(exists("calc_chart"), "астролог портирован нативно");
        assert!(exists("build_knowledge"));
        assert!(exists("find_jhd_attachment"));
        assert!(!exists("draw_card_numbers.ts"), "имя — без расширения");
    }

    #[test]
    fn unknown_tool_is_honest_error() {
        let ctx = test_ctx(Path::new("."));
        let err = run("no_such_tool", "{}", &ctx).unwrap_err();
        assert!(err.contains("нет в реестре"), "{err}");
        assert!(err.contains("draw_card_numbers"), "в ошибке список доступных");
    }

    #[test]
    fn draw_runs_through_registry() {
        let ctx = test_ctx(Path::new("."));
        let out = run("draw_card_numbers", "{\"count\": \"1\"}", &ctx).expect("нативный вызов");
        assert_eq!(out["count"], 1);
    }

    #[test]
    fn manifest_path_matches_ts_relative_layout() {
        let path = cards_manifest_path(Path::new("agents/tarot-master/transitions"));
        assert!(path.ends_with("database/cards.json"));
    }

    /// Сквозная проба на БОЕВОМ графе психотерапевта: имена берутся из
    /// `native_tool`, входы — как их даёт граф, база паттернов и каталог кейсов —
    /// боевые. Проверяет связку всех четырёх тулов, а не только юнит-контракты.
    #[test]
    fn real_psycho_graph_runs_end_to_end_natively() {
        let agents = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        let graph = agents.join("psychotherapist/transitions/main_conversation_flow.yaml");
        let text = std::fs::read_to_string(&graph).expect("боевой граф психотерапевта читается");
        let workflow: crate::domain::workflow_engine::parser::WorkflowDef =
            serde_yaml::from_str(&text).expect("граф — валидный YAML");

        let mut names: Vec<&str> = workflow
            .nodes
            .iter()
            .filter_map(|n| n.native_tool.as_deref())
            .collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(
            names,
            vec![
                "compute_pattern_type",
                "import_neurosis_case",
                "read_pattern_sections",
                "save_neurosis_case"
            ],
            "в графе психотерапевта используются ровно четыре уникальных нативных тула"
        );

        let write_dir = std::env::temp_dir().join("king_orch_psycho_e2e");
        let _ = std::fs::remove_dir_all(&write_dir);
        let ctx = NativeToolCtx {
            workflow_dir: graph.parent().expect("папка графа"),
            agents_dir: &agents,
            tool_write_dir: &write_dir,
            signals_history: Vec::new(),
        };

        // 1) Проверка гейтов до выбора вектора (check_validator_gates) и финальный вердикт (compute_pattern).
        let mut report = serde_json::Map::new();
        report.insert("target".to_string(), json!("страх потери данных"));
        report.insert("e6_state".to_string(), json!("life_event"));
        for key in psycho::E_KEYS {
            report.insert(key.to_string(), json!(true));
            report.insert(format!("{key}_text"), json!(format!("текст {key}")));
        }
        let report_val = Value::Object(report);
        let gates = run(
            "compute_pattern_type",
            &json!({ "report": report_val }).to_string(),
            &ctx,
        )
        .expect("проверка гейтов исполнена");
        assert_eq!(gates["has_situation"], true);
        assert_eq!(gates["core_ready"], true);
        assert_eq!(gates["pattern_found"], false);

        let verdict = run(
            "compute_pattern_type",
            &json!({
                "report": report_val,
                "vector": "Core 5 | Protection 7 | Symptom 1",
            })
            .to_string(),
            &ctx,
        )
        .expect("вердикт исполнен");
        assert_eq!(verdict["pattern_found"], true);
        assert_eq!(verdict["core_type"], "5");

        // 2) Лечебные паттерны по цифрам вердикта (боевая база знаний).
        let sections = run(
            "read_pattern_sections",
            &json!({
                "file": "psychotherapist/database/inner_9_patterns_by_gifts.md",
                "core": verdict["core_type"],
                "floor1": verdict["floor1_type"],
                "floor0": verdict["floor0_type"],
            })
            .to_string(),
            &ctx,
        )
        .expect("секции прочитаны");
        let content = sections["content"].as_str().unwrap();
        assert!(content.contains("лечебный паттерн: Тип 5"));
        assert!(content.contains("лечебный паттерн: Тип 7"));

        // 3) Сохранение кейса в каталог записи движка.
        let saved = run(
            "save_neurosis_case",
            &json!({ "case": verdict["case_report"] }).to_string(),
            &ctx,
        )
        .expect("кейс сохранён");
        assert_eq!(saved["is_new"], true);
        let saved_path = saved["saved_path"].as_str().unwrap();
        assert!(Path::new(saved_path).exists(), "файл кейса на диске");

        // 4) Импорт этого же кейса обратно (сценарий ноды import_cases).
        let catalog = json!([{
            "file_name": saved["file_name"],
            "file_path": saved_path,
            "origin": "test",
        }]);
        let imported = run(
            "import_neurosis_case",
            &json!({ "files": catalog.to_string() }).to_string(),
            &ctx,
        )
        .expect("кейс импортирован");
        assert_eq!(imported["imported_count"], 1);
        assert!(imported["imported_cases_text"]
            .as_str()
            .unwrap()
            .contains("```neurosis_case"));

        let _ = std::fs::remove_dir_all(&write_dir);
    }

    /// Сквозная проба на БОЕВОМ графе: ноды читаются из реального
    /// `agents/tarot-master/transitions/tarot_master.yaml`, имена берутся из
    /// `native_tool`, а карты — из боевого `database/cards.json`.
    /// Это доказательство, что граф и реестр сходятся, а не только юнит-тесты.
    #[test]
    fn real_tarot_graph_runs_end_to_end_natively() {
        let graph = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agents/tarot-master/transitions/tarot_master.yaml");
        let text = std::fs::read_to_string(&graph).expect("боевой граф таро читается");
        let workflow: crate::domain::workflow_engine::parser::WorkflowDef =
            serde_yaml::from_str(&text).expect("граф — валидный YAML");
        let ctx = test_ctx(graph.parent().expect("папка графа"));

        let native_nodes: Vec<&str> = workflow
            .nodes
            .iter()
            .filter_map(|n| n.native_tool.as_deref())
            .collect();
        assert_eq!(
            native_nodes,
            vec!["draw_card_numbers", "lookup_tarot_cards"],
            "в графе таро объявлены ровно два нативных тула"
        );
        for name in &native_nodes {
            assert!(exists(name), "имя '{name}' обязано быть в реестре");
        }

        // Шаг 1: расклад (движок передаёт args как JSON-строку).
        let draw = run("draw_card_numbers", "{\"count\": \"3\"}", &ctx).expect("расклад исполнен");
        assert_eq!(draw["count"], 3);
        assert_eq!(draw["numbers"].as_array().unwrap().len(), 3);

        // Шаг 2: лукап — движок сериализует массивы СТРОКАМИ (контракт графа).
        let lookup_args = serde_json::json!({
            "numbers": draw["numbers"].to_string(),
            "orientations": draw["orientations"].to_string(),
        })
        .to_string();
        let lookup = run("lookup_tarot_cards", &lookup_args, &ctx).expect("лукап исполнен");
        assert_eq!(lookup["count"], 3);
        assert_eq!(lookup["positions"][0], "прошлое");
        let cards = lookup["cards"].as_array().expect("карты — массив");
        assert_eq!(cards.len(), 3);
        // Вложения (`attachments_dir`) собираются по `image_file` — поле обязано быть.
        for card in cards {
            let image = card["image_file"].as_str().unwrap_or_default();
            assert!(!image.is_empty(), "у карты обязан быть image_file: {card}");
            let path = graph
                .parent()
                .unwrap()
                .join("../database/cards")
                .join(image);
            assert!(path.exists(), "файл картинки не найден: {}", path.display());
            let orientation = card["orientation"].as_str().unwrap_or_default();
            assert!(orientation == "upright" || orientation == "reversed");
        }
    }
}
