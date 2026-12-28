//! Детерминированные кастомные тулы команд агентов — узел `custom_tool_call`.
//!
//! Детерминированный бизнес-код команды (генератор расклада, лукап базы, расчёт
//! карты и т.п.) — **нативный Rust-тул** из реестра `domain::agent_tools`.
//! Нода объявляет его именем:
//!
//! - `native_tool` — имя тула из `agent_tools::NATIVE_TOOLS`. Исполняется
//!   В ПРОЦЕССЕ хоста: внешний рантайм не запускается, ничего не скачивается.
//!   Опечатка ловится ДО запуска (`editor_fidelity::NATIVE_TOOL_UNKNOWN`).
//! - `args` — плоский JSON-объект, значения ТОЛЬКО строки (шаблоны проходят
//!   `resolve_template`); нативный тул получает их одной JSON-строкой (тот же
//!   контракт, что был у `Deno.args[0]`).
//! - результат обязан быть JSON-объектом — это `NodeResult.output`, доступный
//!   шаблонам как `{{ nodes.<id>.output.<key> }}`.
//! - любой отказ — честная ошибка узла, workflow останавливается; пустой/нулевой
//!   output «по умолчанию» запрещён.
//!
//! `output_message: true` создаёт сообщение в чат: content = резолвнутый
//! `node.system_message`, а без него — авто-текст-перечень карт из output;
//! вложения собираются из `output.cards[].image_file` относительно
//! `attachments_dir` (отсутствующий файл — ошибка узла, не тихий пропуск).
//!
//! **Deno из этого пути удалён (04.12.2026):** все L4-тулы агентов портированы на
//! Rust (`agents/*/tools/*.ts` → `archive/agent_tools/`). Внешний рантайм остался
//! только у стенда замеров LLM (`coding_bench`, задачи с `run_with: "deno"`).

use super::nodes::NodeResult;
use super::parser::{NodeDef, WorkflowDef};
use super::{WorkflowContext, WorkflowRunner};
use crate::infra::{ChatAttachment, ChatMessage};
use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

/// Лимит дампа output в лог (§2.5).
const LOG_DUMP_LIMIT: usize = 500;

pub fn execute_node<L, S, C>(
    node: &NodeDef,
    workflow: &WorkflowDef,
    context: &mut WorkflowContext,
    runner: &mut WorkflowRunner<L, S, C>,
) -> Result<NodeResult, String>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&crate::infra::SubCall) + Clone + Send + Sync + 'static,
{
    let workflow_dir = Path::new(&workflow.parent_dir);
    let args_json = build_args_json(&node.args, context)?;

    // Нативный тул: исполняется в процессе, внешний рантайм не запускается.
    // Контракт ноды — JSON-строка на входе, JSON-объект на выходе.
    let name = node
        .native_tool
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "[custom_tool:{}] поле native_tool обязательно: имя тула из реестра \
                 (доступны: {})",
                node.id,
                crate::domain::agent_tools::known_tools().join(", ")
            )
        })?;

    (runner.log_cb)(format!(
        "[custom_tool:{}] нативный тул {name} args={args_json}",
        node.id
    ));
    let started = Instant::now();
    // История signal-сообщений сессии (SSOT-replay psycho_v2): прошлые ходы
    // лежат в messages[] (type:"signal"), а `{{ signals }}` даёт только текущий
    // ход — поэтому карточка кейса восстанавливается из этого среза.
    let signals_history: Vec<&ChatMessage> = context
        .messages
        .iter()
        .filter(|m| m.msg_type == "signal")
        .collect();
    let ctx = crate::domain::agent_tools::NativeToolCtx {
        workflow_dir,
        agents_dir: runner.agents_dir,
        tool_write_dir: &runner.tool_write_dir,
        signals_history,
    };
    let output = crate::domain::agent_tools::run(name, &args_json, &ctx)
        .map_err(|e| format!("[custom_tool:{}] нативный тул {name} — {e}", node.id))?;
    let label = format!("native:{name}");

    if !output.is_object() {
        return Err(format!(
            "[custom_tool:{}] результат тула {label} обязан быть JSON-объектом, получено: {}",
            node.id,
            dump(&output.to_string())
        ));
    }

    (runner.log_cb)(format!(
        "[custom_tool:{}] тул {label} готов за {} мс: {}",
        node.id,
        started.elapsed().as_millis(),
        dump(&output.to_string())
    ));

    // Самореференс: system_message ноды может ссылаться на собственный output
    // (`{{ nodes.<own>.output.X }}` — save_neurosis_case печатает кейс-JSON
    // фенс-блоком в чат). run_workflow вставляет output в node_outputs ПОСЛЕ
    // execute_node (mod.rs) — вставим здесь заранее, идемпотентно: run_workflow
    // перезапишет тем же значением.
    if !node.disabled {
        context.node_outputs.insert(node.id.clone(), output.clone());
    }

    if node.output_message {
        let attachments = build_attachments(&output, workflow_dir, node.attachments_dir.as_deref())?;
        let content = match node.system_message.as_deref().map(str::trim) {
            Some(text) if !text.is_empty() => context.resolve_template(text),
            _ => auto_message_content(&output),
        };
        let msg = ChatMessage {
            id: Some(format!("msg_{}", runner.msg_counter)),
            msg_type: "message".to_string(),
            content,
            sub_calls: None,
            author: Some("system".to_string()),
            model: None,
            time_sec: None,
            attachments: if attachments.is_empty() { None } else { Some(attachments) },
            phase: None,
            author_name: Some(workflow.name.clone()),
        };
        context.messages.push(msg);
        *runner.msg_counter += 1;
        context.output_emitted = true;
    }

    Ok(NodeResult {
        output,
        next_node: None,
        next_nodes: vec![],
    })
}

/// Собирает args в плоский JSON-объект: значения ТОЛЬКО строки, шаблоны
/// резолвятся контекстом (`{{ nodes.X.output.Y }}` и т.п.).
fn build_args_json(
    args: &Option<HashMap<String, serde_yaml::Value>>,
    context: &WorkflowContext,
) -> Result<String, String> {
    let mut json = serde_json::Map::new();
    if let Some(args) = args {
        for (key, value) in args {
            let s = match value {
                serde_yaml::Value::String(s) => context.resolve_template(s),
                other => {
                    return Err(format!(
                        "args.{}: значение обязано быть строкой (шаблоны резолвит движок), получено {:?}",
                        key, other
                    ))
                }
            };
            json.insert(key.clone(), serde_json::Value::String(s));
        }
    }
    serde_json::to_string(&serde_json::Value::Object(json))
        .map_err(|e| format!("Не удалось сериализовать args: {}", e))
}

/// Вложения из `output.cards[].image_file` относительно `attachments_dir`.
fn build_attachments(
    output: &serde_json::Value,
    workflow_dir: &Path,
    attachments_dir: Option<&str>,
) -> Result<Vec<ChatAttachment>, String> {
    let mut attachments = Vec::new();
    let Some(cards) = output.get("cards").and_then(|v| v.as_array()) else {
        return Ok(attachments);
    };
    let dir_rel = attachments_dir.map(str::trim).filter(|s| !s.is_empty());
    for card in cards {
        let image_file = card
            .get("image_file")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let Some(image_file) = image_file else {
            continue;
        };
        let Some(dir_rel) = dir_rel else {
            return Err(
                "output_message=true требует attachments_dir, когда output.cards содержит image_file"
                    .to_string(),
            );
        };
        let path = workflow_dir.join(dir_rel).join(image_file);
        if !path.is_file() {
            return Err(format!("Файл карты недоступен: {}", path.display()));
        }
        attachments.push(ChatAttachment {
            file_name: image_file.to_string(),
            mime_type: attachment_mime(&path)?.to_string(),
            data_base64: String::new(),
            file_path: Some(path.to_string_lossy().to_string()),
            is_dir: Some(false),
        });
    }
    Ok(attachments)
}

fn attachment_mime(path: &Path) -> Result<&'static str, String> {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("jpg") | Some("jpeg") => Ok("image/jpeg"),
        Some("png") => Ok("image/png"),
        Some("webp") => Ok("image/webp"),
        other => Err(format!(
            "Недопустимое расширение вложения {:?}: {}",
            other,
            path.display()
        )),
    }
}

/// Авто-текст сообщения без `node.system_message`: перечень карт из output.
/// Движок не знает про Таро — имена берутся из поля `name_ru` (фоллбэк `name`).
fn auto_message_content(output: &serde_json::Value) -> String {
    let names: Vec<&str> = output
        .get("cards")
        .and_then(|v| v.as_array())
        .map(|cards| {
            cards
                .iter()
                .filter_map(|c| {
                    c.get("name_ru")
                        .or_else(|| c.get("name"))
                        .and_then(|v| v.as_str())
                })
                .collect()
        })
        .unwrap_or_default();
    if names.is_empty() {
        "Карты разложены".to_string()
    } else {
        format!("Карты: {}", names.join(", "))
    }
}

fn dump(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= LOG_DUMP_LIMIT {
        text.to_string()
    } else {
        let cut: String = text.chars().take(LOG_DUMP_LIMIT).collect();
        format!("{}… [обрезано]", cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::workflow_engine::parser::NodeType;
    use std::path::PathBuf;

    #[test]
    fn yaml_roundtrip_keeps_custom_tool_fields() {
        let yaml = r#"id: draw_cards
type: custom_tool_call
native_tool: draw_card_numbers
args:
  count: "3"
attachments_dir: ../database/cards
output_message: true
"#;
        let node: NodeDef = serde_yaml::from_str(yaml).expect("нода распарсена");
        assert_eq!(node.node_type, NodeType::CustomToolCall);
        assert_eq!(node.native_tool.as_deref(), Some("draw_card_numbers"));
        assert_eq!(node.args.as_ref().unwrap()["count"], "3");
        assert_eq!(node.attachments_dir.as_deref(), Some("../database/cards"));
        assert!(node.output_message);

        let serialized = serde_yaml::to_string(&node).expect("сериализована");
        let back: NodeDef = serde_yaml::from_str(&serialized).expect("обратно распарсена");
        assert_eq!(back.native_tool, node.native_tool);
        assert_eq!(back.args, node.args);
        assert_eq!(back.attachments_dir, node.attachments_dir);
        assert!(back.output_message);
    }

    #[test]
    fn custom_fields_absent_in_other_node_types() {
        let yaml = "id: w\ntype: llm_worker\nagent: someone\ntask: do\n";
        let node: NodeDef = serde_yaml::from_str(yaml).expect("нода распарсена");
        assert!(node.native_tool.is_none());
        assert!(node.args.is_none());
        assert!(node.attachments_dir.is_none());
        assert!(!node.output_message);
        let serialized = serde_yaml::to_string(&node).expect("сериализована");
        assert!(!serialized.contains("native_tool"), "поля custom_tool не должны попадать в чужие ноды: {}", serialized);
    }

    /// Старое поле `tool_file` (Deno-путь, удалён 04.12.2026) больше не поле
    /// схемы: serde его молча выбрасывает, `native_tool` остаётся пустым.
    /// Пара «поле потеряно + нет реализации» обязана быть видна в редакторе
    /// (`YAML_FIELD_DROPPED` + `CUSTOM_TOOL_NATIVE_MISSING`), а не выглядеть
    /// рабочим графом — иначе старая нода молча не выполнилась бы.
    #[test]
    fn legacy_tool_file_is_dropped_and_reported() {
        let graph_yaml = "name: t\nentry: t\nnodes:\n- id: t\n  type: custom_tool_call\n  tool_file: ../tools/x.ts\nedges: []\n";
        let source: serde_yaml::Value = serde_yaml::from_str(graph_yaml).expect("YAML");
        let workflow: WorkflowDef = serde_yaml::from_value(source.clone()).expect("граф распарсен");
        let node = &workflow.nodes[0];
        assert!(node.native_tool.is_none(), "tool_file не заполняет native_tool");

        let diagnostics =
            crate::domain::workflow_engine::analyze_workflow_fidelity(&source, &workflow)
                .expect("анализ не падает");
        let codes: Vec<&str> = diagnostics.iter().map(|d| d.code.as_str()).collect();
        assert!(
            codes.contains(&"YAML_FIELD_DROPPED"),
            "потеря поля tool_file не показана: {codes:?}"
        );
        assert!(
            codes.contains(&"CUSTOM_TOOL_NATIVE_MISSING"),
            "нет диагностики отсутствия реализации: {codes:?}"
        );
    }

    #[test]
    fn args_non_string_value_is_rejected() {
        let node: NodeDef =
            serde_yaml::from_str("id: t\ntype: custom_tool_call\nnative_tool: draw_card_numbers\nargs:\n  count: 3\n")
                .expect("нода");
        let context = WorkflowContext::new("test".to_string(), vec![], vec![]);
        let err = build_args_json(&node.args, &context).expect_err("не-строка обязана упасть");
        assert!(err.contains("count"), "ошибка называет поле: {}", err);
    }

    #[test]
    fn args_templates_resolved_and_serialized() {
        let node: NodeDef = serde_yaml::from_str(
            "id: t\ntype: custom_tool_call\nnative_tool: draw_card_numbers\nargs:\n  count: \"{{ user_message }}\"\n",
        )
        .expect("нода");
        let mut context = WorkflowContext::new("3".to_string(), vec![], vec![]);
        let json = build_args_json(&node.args, &mut context).expect("args собраны");
        assert_eq!(json, r#"{"count":"3"}"#);
    }

    #[test]
    fn attachments_built_from_output_cards() {
        let output: serde_json::Value = serde_json::from_str(
            r#"{"count": 2, "cards": [
                {"name_ru": "Шут", "image_file": "RWS_Tarot_00_Fool.jpg"},
                {"name_ru": "Маг", "image_file": "RWS_Tarot_01_Magician.jpg"}
            ]}"#,
        )
        .expect("output распарсен");
        let base = std::env::temp_dir().join("king_orch_attachments_test");
        let cards_dir = base.join("cards");
        std::fs::create_dir_all(&cards_dir).expect("создано");
        std::fs::write(cards_dir.join("RWS_Tarot_00_Fool.jpg"), b"jpg").expect("файл 1");
        std::fs::write(cards_dir.join("RWS_Tarot_01_Magician.jpg"), b"jpg").expect("файл 2");

        let attachments =
            build_attachments(&output, &base, Some("cards")).expect("вложения собраны");
        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].file_name, "RWS_Tarot_00_Fool.jpg");
        assert_eq!(attachments[0].mime_type, "image/jpeg");
        assert!(attachments[0].file_path.as_deref().unwrap_or("").ends_with("RWS_Tarot_00_Fool.jpg"));
        assert_eq!(attachments[0].data_base64, "");
        assert_eq!(attachments[0].is_dir, Some(false));
    }

    #[test]
    fn missing_card_file_is_honest_error() {
        let output: serde_json::Value = serde_json::from_str(
            r#"{"cards": [{"name_ru": "Шут", "image_file": "missing.jpg"}]}"#,
        )
        .expect("output распарсен");
        let base = std::env::temp_dir().join("king_orch_attachments_missing");
        std::fs::create_dir_all(&base).expect("создано");
        let err = build_attachments(&output, &base, Some("cards"))
            .expect_err("отсутствующий файл — ошибка узла");
        assert!(err.contains("недоступен"), "{}", err);
    }

    #[test]
    fn attachments_without_dir_is_error_when_cards_present() {
        let output: serde_json::Value = serde_json::from_str(
            r#"{"cards": [{"name_ru": "Шут", "image_file": "x.jpg"}]}"#,
        )
        .expect("output распарсен");
        let err = build_attachments(&output, Path::new("."), None)
            .expect_err("output_message без attachments_dir и с карточками — ошибка");
        assert!(err.contains("attachments_dir"), "{}", err);
    }

    #[test]
    fn auto_message_lists_card_names() {
        let one: serde_json::Value =
            serde_json::from_str(r#"{"cards": [{"name_ru": "Шут"}]}"#).expect("output");
        assert_eq!(auto_message_content(&one), "Карты: Шут");
        let three: serde_json::Value = serde_json::from_str(
            r#"{"cards": [{"name_ru": "Шут"}, {"name_ru": "Маг"}, {"name": "World"}]}"#,
        )
        .expect("output");
        assert_eq!(auto_message_content(&three), "Карты: Шут, Маг, World");
        let empty: serde_json::Value = serde_json::from_str("{}").expect("output");
        assert_eq!(auto_message_content(&empty), "Карты разложены");
    }

    // ── Гейты контента команды «Таролог» (PRP §4) ──

    /// Корень проекта (src-tauri/..) — для чтения боевых файлов из agents/.
    fn project_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("корень проекта")
            .to_path_buf()
    }

    /// gate_cards_json: manifest карт — валидный JSON, ровно 78 записей,
    /// number уникальны и покрывают 0..77, каждый image_file существует на диске,
    /// тексты непусты, id/arcana/rank согласованы с зафиксированной нумерацией.
    #[test]
    fn production_cards_json_gate() {
        let team = project_root().join("agents/tarot-master");
        let manifest_path = team.join("database/cards.json");
        let text = std::fs::read_to_string(&manifest_path)
            .expect("cards.json читается (agents/tarot-master/database/)");
        let cards: Vec<serde_json::Value> = serde_json::from_str(&text).expect("cards.json — JSON-массив");

        assert_eq!(cards.len(), 78, "в manifest ровно 78 карт");

        let mut numbers = std::collections::HashSet::new();
        let mut ids = std::collections::HashSet::new();
        for card in &cards {
            let number = card["number"].as_u64().expect("number — целое") as i64;
            assert!(
                (0..=77).contains(&number),
                "number {} вне диапазона 0..77",
                number
            );
            assert!(numbers.insert(number), "number {} дублируется", number);

            let id = card["id"].as_str().expect("id — строка");
            assert!(!id.is_empty() && ids.insert(id.to_string()), "id {} пуст или дублируется", id);

            // Нумерация зафиксирована в PRP §3.1: 0–21 старшие, 22–35 жезлы,
            // 36–49 кубки, 50–63 мечи, 64–77 пентакли.
            let arcana = card["arcana"].as_str().expect("arcana — строка");
            let expected_arcana = match number {
                0..=21 => "major",
                22..=35 => "wands",
                36..=49 => "cups",
                50..=63 => "swords",
                _ => "pentacles",
            };
            assert_eq!(arcana, expected_arcana, "arcana не согласована с number {}", number);

            let rank = card["rank"].as_str().expect("rank — строка");
            assert!(!rank.is_empty(), "rank пуст у number {}", number);
            if number < 22 {
                assert_eq!(
                    rank,
                    number.to_string(),
                    "у старшего аркана rank обязан совпадать с number"
                );
            }

            for field in ["name_en", "name_ru", "keywords_ru", "upright_ru", "reversed_ru", "image_file"] {
                let value = card[field].as_str().unwrap_or_else(|| {
                    panic!("у number {} поле {} отсутствует или не строка", number, field)
                });
                assert!(
                    !value.trim().is_empty(),
                    "у number {} поле {} пустое",
                    number,
                    field
                );
            }
            assert!(
                card["upright_ru"].as_str().unwrap_or("").chars().count() >= 80,
                "upright_ru у number {} подозрительно короткий",
                number
            );
            assert!(
                card["reversed_ru"].as_str().unwrap_or("").chars().count() >= 80,
                "reversed_ru у number {} подозрительно короткий",
                number
            );

            let image_file = card["image_file"].as_str().expect("image_file — строка");
            let image_path = team.join("database/cards").join(image_file);
            assert!(
                image_path.is_file(),
                "файл карты {} не найден в database/cards/",
                image_path.display()
            );
        }
        assert_eq!(numbers.len(), 78, "number должны покрывать 0..77 без пропусков");
        assert_eq!(ids.len(), 78, "id уникальны");
    }

    // ── Гейты команды «Психотерапевт» ──

    /// Боевая папка психотерапевта (база знаний паттернов).
    fn psycho_team_dir() -> PathBuf {
        project_root().join("agents/psychotherapist")
    }

    /// gate_inner_9_patterns_by_gifts_headings: лечебная база обязана иметь РОВНО
    /// заголовки `## 1`..`## 9` без постфиксов. Регрессия `## 2*`: regex
    /// заголовка требует после номера пробел/конец строки, поэтому при
    /// корректном вызове с "## 2" секция «не находилась» — а нода чтения
    /// базы по номеру от pattern_finder ломалась бы на всём пути паттерна 2.
    #[test]
    fn gate_inner_9_patterns_by_gifts_headings() {
        let path = psycho_team_dir().join("database/inner_9_patterns_by_gifts.md");
        let text = std::fs::read_to_string(&path).expect("база паттернов читается");

        let mut headings: Vec<&str> = text
            .lines()
            .filter(|l| l.trim_start().starts_with("## ") && !l.trim_start().starts_with("###"))
            .map(|l| l.trim())
            .collect();
        headings.sort_unstable();
        let expected: Vec<String> = (1..=9).map(|n| format!("## {}", n)).collect();
        assert_eq!(
            headings, expected,
            "заголовки лечебной базы обязаны быть ровно ## 1..## 9 без постфиксов"
        );
    }

    // ─── Нативные L4-тулы (порт agents/*/tools/*.ts на Rust, 04.12.26) ───

    #[test]
    fn yaml_roundtrip_keeps_native_tool_field() {
        let node: NodeDef = serde_yaml::from_str(
            "id: draw_card_numbers\ntype: custom_tool_call\nnative_tool: draw_card_numbers\nargs:\n  count: \"3\"\n",
        )
        .expect("нода распарсена");
        assert_eq!(node.native_tool.as_deref(), Some("draw_card_numbers"));

        let back = serde_yaml::to_string(&node).expect("сериализация");
        assert!(back.contains("native_tool: draw_card_numbers"), "{back}");
        assert!(!back.contains("tool_file"), "мёртвое поле не возвращается: {back}");
    }

    #[test]
    fn native_unknown_name_is_honest_error_from_registry() {
        // Рантайм-дверь тоже честна: имя вне реестра — внятный отказ, а не паника.
        let ctx = crate::domain::agent_tools::NativeToolCtx {
            workflow_dir: Path::new("."),
            agents_dir: Path::new("."),
            tool_write_dir: Path::new("."),
            signals_history: Vec::new(),
        };
        let err = crate::domain::agent_tools::run("nope", "{}", &ctx).unwrap_err();
        assert!(err.contains("нет в реестре"), "{err}");
    }
}
