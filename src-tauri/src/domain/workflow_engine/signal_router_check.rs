//! Статическая полнота `signal_router` без `default` (Q10, 19.12.2026).
//!
//! В рантайме `nodes::resolve_signal_route` берёт значение поля сигнала, ищет
//! кейс с таким ключом и, не найдя, уходит в `default`. Нет ни кейса, ни
//! `default` — прогон обрывается ошибкой «ветка не может продолжиться»
//! (`nodes.rs`, ветка `SignalRouter`) уже после того, как модель потратила
//! ход. Для enum-поля это проверяемо статически: множество значений известно
//! из `signals/root.schema.json`, значит непокрытый кейс — ошибка конфигурации,
//! и она ловится при загрузке/сохранении графа (fail-fast, как `entry` и
//! `inject_response`), а не в рантайме.
//!
//! Проверяются только маршрутизаторы БЕЗ `default`: с ним тупик невозможен по
//! построению. Сигнал не из `root.schema.json` (факт, устаревший ключ) — вне
//! проверки: множество значений неизвестно. Значение сигнала проверка читает
//! той же функцией, что и рантайм (`nodes::signal_scalar_to_route_key`: ключ
//! кейса — строка, bool → "true"/"false"), а поле берёт один сегмент без
//! точечной навигации — иначе она расходилась бы с тем, что проверяет.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use serde_json::Value;

use super::editor_fidelity::GraphDiagnostic;
use super::parser::{NodeDef, NodeType, WorkflowDef};
use super::signal_consumer_check::{signal_contracts, signals_dir_of};
use crate::domain::signals::load_signal_contract;

pub fn collect_signal_router_diagnostics(workflow: &WorkflowDef) -> Vec<GraphDiagnostic> {
    let Some(signals_dir) = signals_dir_of(workflow) else {
        return Vec::new();
    };
    let contracts = signal_contracts(Some(&signals_dir));
    if contracts.is_empty() {
        return Vec::new();
    }

    let mut diagnostics = Vec::new();
    for node in &workflow.nodes {
        // С `default` маршрут есть при любом значении — проверять нечего.
        if node.node_type != NodeType::SignalRouter || node.default.is_some() {
            continue;
        }
        let signal_name = node.signal_name.as_deref().unwrap_or("");
        let field = node.field.as_deref().unwrap_or("");
        let Some(schema) = signal_value_schema(&signals_dir, &contracts, signal_name) else {
            continue;
        };
        diagnostics.extend(node_diagnostics(node, signal_name, field, &schema));
    }
    diagnostics
}

/// Та же проверка для графа, распарсенного из строки (редактор перед записью
/// файла): окружение сигналов ищется относительно папки сохраняемого файла.
pub fn collect_signal_router_diagnostics_at(
    workflow: &WorkflowDef,
    path: &Path,
) -> Vec<GraphDiagnostic> {
    let mut located = workflow.clone();
    located.parent_dir = path
        .parent()
        .unwrap_or(Path::new("."))
        .to_string_lossy()
        .to_string();
    collect_signal_router_diagnostics(&located)
}

/// Схема значения сигнала по его ключу. Ключ может быть объявлен несколькими
/// агентами (`validator_report` у боевого валидатора и у стендов замера):
/// расхождение схем делает множество значений неоднозначным — `None`, проверка
/// пропускается.
fn signal_value_schema(
    signals_dir: &Path,
    contracts: &HashMap<String, String>,
    signal_name: &str,
) -> Option<Value> {
    let mut schemas = contracts
        .iter()
        .filter(|(_, key)| key.as_str() == signal_name)
        .filter_map(|(agent_id, _)| load_signal_contract(signals_dir, agent_id))
        .map(|contract| contract.value_schema);
    let first = schemas.next()?;
    schemas.all(|other| other == first).then_some(first)
}

fn node_diagnostics(
    node: &NodeDef,
    signal_name: &str,
    field: &str,
    value_schema: &Value,
) -> Vec<GraphDiagnostic> {
    let (subject, field_location) = if field.is_empty() {
        (format!("сигнал «{}»", signal_name), "signal_name")
    } else {
        (
            format!("поле «{}» сигнала «{}»", field, signal_name),
            "field",
        )
    };
    let mut out = Vec::new();

    let property = if field.is_empty() {
        Some(value_schema)
    } else {
        value_schema
            .get("properties")
            .and_then(|props| props.get(field))
    };
    let Some(property) = property else {
        out.push(diagnostic(
            node,
            field_location,
            "SIGNAL_ROUTER_FIELD_UNKNOWN",
            format!(
                "signal_router «{}» без default читает {}, но у сигнала нет такого поля в схеме \
                 (signals/root.schema.json): рантайм всегда получит пустое значение и оборвёт \
                 ветку. Исправьте имя поля или задайте default",
                node.id, subject
            ),
        ));
        return out;
    };

    // Поле вне `required` модель может не выдать: значение пустое, кейс под
    // него не совпал, default нет — тот же тупик.
    if !field.is_empty() && !schema_requires(value_schema, field) {
        out.push(diagnostic(
            node,
            field_location,
            "SIGNAL_ROUTER_FIELD_OPTIONAL",
            format!(
                "signal_router «{}» без default читает {}, но оно не входит в required схемы \
                 сигнала: модель может его не выдать, значение будет пустым и ветка оборвётся. \
                 Внесите поле в required или задайте default",
                node.id, subject
            ),
        ));
    }

    match field_domain(property) {
        FieldDomain::Open => out.push(diagnostic(
            node,
            "cases_priority",
            "SIGNAL_ROUTER_FIELD_NOT_ENUM",
            format!(
                "signal_router «{}» без default читает {}, у которого нет enum: множество \
                 значений открыто, кейсами его не покрыть. Задайте default",
                node.id, subject
            ),
        )),
        FieldDomain::Enum(values) => {
            let missing: Vec<String> = values
                .into_iter()
                .filter(|value| !covers(node, value))
                .collect();
            if !missing.is_empty() {
                out.push(diagnostic(
                    node,
                    "cases_priority",
                    "SIGNAL_ROUTER_ENUM_UNCOVERED",
                    format!(
                        "signal_router «{}» без default: кейсы обязаны покрывать весь enum {}. Не \
                         покрыты: {}. Такое значение оборвёт ветку ошибкой после хода модели — \
                         добавьте кейсы или задайте default",
                        node.id,
                        subject,
                        missing.join(", ")
                    ),
                ));
            }
        }
    }
    out
}

/// Кейс считается покрывающим, только если ведёт куда-то: рантайм берёт `to`
/// совпавшего кейса как есть и к `default` уже не возвращается.
fn covers(node: &NodeDef, value: &str) -> bool {
    node.cases_priority
        .iter()
        .flatten()
        .any(|case| case.key == value && !case.to.is_empty())
}

fn schema_requires(value_schema: &Value, field: &str) -> bool {
    value_schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| required.iter().any(|r| r.as_str() == Some(field)))
}

fn diagnostic(node: &NodeDef, location_field: &str, code: &str, message: String) -> GraphDiagnostic {
    GraphDiagnostic {
        code: code.to_string(),
        location: format!("nodes[id={}].{}", node.id, location_field),
        message,
    }
}

/// Множество значений поля в рантайм-форме (`resolve_signal_route`).
enum FieldDomain {
    Enum(BTreeSet<String>),
    /// Схема поля не ограничивает значения — покрыть их кейсами нельзя.
    Open,
}

fn field_domain(property: &Value) -> FieldDomain {
    if let Some(values) = enum_values(property) {
        return FieldDomain::Enum(values);
    }
    if let Some(single) = property.get("const") {
        return FieldDomain::Enum(BTreeSet::from([runtime_form(single)]));
    }
    // Bool-поле без enum: рантайм приводит его к строкам "true"/"false".
    if property.get("type").and_then(Value::as_str) == Some("boolean") {
        return FieldDomain::Enum(BTreeSet::from(["false".to_string(), "true".to_string()]));
    }
    FieldDomain::Open
}

/// Значения `enum` в рантайм-форме. Неперечислимые (числа, объекты) рантайм
/// не прочитает вовсе — они остаются «не покрытыми», что проверка и сообщает.
fn enum_values(property: &Value) -> Option<BTreeSet<String>> {
    let list = property.get("enum")?.as_array()?;
    Some(list.iter().map(runtime_form).collect())
}

/// Скаляры — рантайм-формой `signal_scalar_to_route_key` (значение здесь уже
/// выбрано из схемы, поле пустое); всё остальное рантайм не читает, и в
/// сообщение оно попадает своим JSON-текстом как непокрытое.
fn runtime_form(value: &Value) -> String {
    super::nodes::signal_scalar_to_route_key(value, "")
        .unwrap_or_else(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    use super::super::editor_fidelity::analyze_workflow_fidelity;
    use super::super::parser::discover_workflow_file;

    /// Контракт с полным набором вырожденных случаев: enum-поле, bool-поле,
    /// открытое строковое поле, поле вне `required` + скалярный сигнал.
    const SCHEMA: &str = r#"{
        "agents": {
            "backend/decider": {
                "key": "decision",
                "value": {
                    "type": "object",
                    "properties": {
                        "next_step": { "type": "string", "enum": ["immerse", "deepen"] },
                        "flag": { "type": "boolean" },
                        "note": { "type": "string" },
                        "extra": { "type": "string", "enum": ["a", "b"] }
                    },
                    "required": ["next_step", "flag", "note"]
                }
            },
            "archive/keeper": {
                "key": "focus",
                "value": { "type": "string", "enum": ["A", "B"] }
            }
        }
    }"#;

    /// Окружение как в бою: `<tmp>/signals/root.schema.json` на уровень выше
    /// папки графа `<tmp>/work/`.
    fn workspace_with_schema(tag: &str, schema_json: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "ko_signal_router_{}_{}",
            tag,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("work")).unwrap();
        fs::create_dir_all(root.join("signals")).unwrap();
        fs::write(
            root.join("signals").join("root.schema.json"),
            schema_json,
        )
        .unwrap();
        root
    }

    fn workspace(tag: &str) -> PathBuf {
        workspace_with_schema(tag, SCHEMA)
    }

    /// Граф: вход → маршрутизатор сигнала (без исполнителя сигнала — проверке
    /// нужна только топология маршрутизации). Ключи кейсов в кавычках: без них
    /// YAML читает `true`/`false` как bool, а строгий `deserialize_cases_priority`
    /// не-строчный ключ отклоняет.
    fn graph_yaml(signal: &str, field: &str, case_keys: &[&str], default: Option<&str>) -> String {
        let cases = case_keys
            .iter()
            .map(|key| format!("      - key: \"{key}\"\n        to: user_message\n"))
            .collect::<String>();
        let default = default
            .map(|d| format!("    default: {d}\n"))
            .unwrap_or_default();
        format!(
            "name: Router Test\n\
             entry: user_message\n\
             nodes:\n\
             \x20 - id: user_message\n\
             \x20   type: user_message\n\
             \x20 - id: router\n\
             \x20   type: signal_router\n\
             \x20   signal_name: {signal}\n\
             \x20   field: \"{field}\"\n\
             \x20   cases_priority:\n\
             {cases}\
             {default}\
             edges:\n\
             \x20 - from: user_message\n\
             \x20   to: router\n"
        )
    }

    fn parse(yaml: &str, graph_dir: &Path) -> WorkflowDef {
        let mut wf: WorkflowDef =
            serde_yaml::from_str(yaml).expect("фикстурный YAML обязан парситься");
        wf.parent_dir = graph_dir.to_string_lossy().to_string();
        wf.team = crate::domain::workflow_engine::parser::team_of_workflow_path(
            &graph_dir.join("wf.yaml"),
        );
        wf
    }

    fn write_graph(root: &Path, yaml: &str) -> PathBuf {
        let path = root.join("work").join("test_flow.yaml");
        fs::write(&path, yaml).unwrap();
        path
    }

    fn codes(diagnostics: &[GraphDiagnostic]) -> Vec<&str> {
        diagnostics.iter().map(|d| d.code.as_str()).collect()
    }

    #[test]
    fn router_without_default_must_cover_the_whole_enum() {
        let root = workspace("uncovered");
        let wf = parse(
            &graph_yaml("decision", "next_step", &["immerse"], None),
            &root.join("work"),
        );
        let diagnostics = collect_signal_router_diagnostics(&wf);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_ENUM_UNCOVERED"]);
        assert_eq!(diagnostics[0].location, "nodes[id=router].cases_priority");
        let message = &diagnostics[0].message;
        assert!(message.contains("deepen"), "нет имени непокрытого значения: {message}");
        assert!(message.contains("next_step"), "нет имени поля: {message}");
        assert!(message.contains("decision"), "нет привязки к сигналу: {message}");
    }

    #[test]
    fn full_enum_coverage_passes() {
        let root = workspace("covered");
        let wf = parse(
            &graph_yaml("decision", "next_step", &["deepen", "immerse"], None),
            &root.join("work"),
        );
        assert!(collect_signal_router_diagnostics(&wf).is_empty());
    }

    /// Спец: «с `default` не проверяется» — маршрут есть при любом значении.
    #[test]
    fn default_presence_skips_the_check() {
        let root = workspace("with_default");
        let graph_dir = root.join("work");
        for (field, cases) in [
            ("next_step", vec!["immerse"]),
            ("note", vec![]),
            ("nope", vec![]),
        ] {
            let wf = parse(
                &graph_yaml("decision", field, &cases, Some("user_message")),
                &graph_dir,
            );
            assert!(
                collect_signal_router_diagnostics(&wf).is_empty(),
                "с default поле «{field}» проверяться не должно"
            );
        }
    }

    /// Bool-поле рантайм читает как строки "true"/"false" — ровно два значения.
    #[test]
    fn boolean_field_has_exactly_two_values() {
        let root = workspace("bool");
        let graph_dir = root.join("work");
        let partial = parse(
            &graph_yaml("decision", "flag", &["true"], None),
            &graph_dir,
        );
        let diagnostics = collect_signal_router_diagnostics(&partial);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_ENUM_UNCOVERED"]);
        assert!(diagnostics[0].message.contains("false"));

        let full = parse(
            &graph_yaml("decision", "flag", &["false", "true"], None),
            &graph_dir,
        );
        assert!(collect_signal_router_diagnostics(&full).is_empty());
    }

    /// Кейс без адресата — не покрытие: рантайм взял бы пустой `to` и не дошёл
    /// бы до `default`.
    #[test]
    fn case_with_empty_target_does_not_cover() {
        let root = workspace("empty_to");
        let yaml = graph_yaml("decision", "next_step", &["immerse"], None).replace(
            "      - key: \"immerse\"\n        to: user_message\n",
            "      - key: \"immerse\"\n        to: \"\"\n      - key: \"deepen\"\n        to: user_message\n",
        );
        let wf = parse(&yaml, &root.join("work"));
        let diagnostics = collect_signal_router_diagnostics(&wf);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_ENUM_UNCOVERED"]);
        assert!(diagnostics[0].message.contains("immerse"));
    }

    #[test]
    fn open_field_cannot_be_covered() {
        let root = workspace("open");
        let graph_dir = root.join("work");
        let wf = parse(&graph_yaml("decision", "note", &["anything"], None), &graph_dir);
        let diagnostics = collect_signal_router_diagnostics(&wf);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_FIELD_NOT_ENUM"]);
        assert_eq!(diagnostics[0].location, "nodes[id=router].cases_priority");
    }

    #[test]
    fn unknown_field_is_reported() {
        let root = workspace("unknown_field");
        let wf = parse(&graph_yaml("decision", "nope", &["immerse"], None), &root.join("work"));
        let diagnostics = collect_signal_router_diagnostics(&wf);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_FIELD_UNKNOWN"]);
        assert_eq!(diagnostics[0].location, "nodes[id=router].field");
        assert!(diagnostics[0].message.contains("nope"));
    }

    /// Полный enum, но поле вне `required`: модель может его не выдать.
    #[test]
    fn optional_field_is_reported_even_with_full_coverage() {
        let root = workspace("optional");
        let wf = parse(
            &graph_yaml("decision", "extra", &["a", "b"], None),
            &root.join("work"),
        );
        let diagnostics = collect_signal_router_diagnostics(&wf);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_FIELD_OPTIONAL"]);
    }

    /// Скалярный сигнал (пустой `field`): enum — у самого значения.
    #[test]
    fn scalar_signal_routes_on_its_own_enum() {
        let root = workspace("scalar");
        let graph_dir = root.join("work");
        let partial = parse(&graph_yaml("focus", "", &["A"], None), &graph_dir);
        let diagnostics = collect_signal_router_diagnostics(&partial);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_ENUM_UNCOVERED"]);
        assert!(diagnostics[0].message.contains("B"));

        let full = parse(&graph_yaml("focus", "", &["A", "B"], None), &graph_dir);
        assert!(collect_signal_router_diagnostics(&full).is_empty());
    }

    /// Сигнал вне `root.schema.json` (факт, устаревший ключ) — множество
    /// значений неизвестно, проверка не выдумывает отказ.
    #[test]
    fn signal_without_contract_is_skipped() {
        let root = workspace("no_contract");
        let wf = parse(
            &graph_yaml("not_a_contract_key", "next_step", &["immerse"], None),
            &root.join("work"),
        );
        assert!(collect_signal_router_diagnostics(&wf).is_empty());
    }

    #[test]
    fn graph_without_signal_environment_is_skipped() {
        let yaml = graph_yaml("decision", "next_step", &[], None);
        let wf: WorkflowDef = serde_yaml::from_str(&yaml).unwrap();
        assert!(wf.parent_dir.is_empty());
        assert!(collect_signal_router_diagnostics(&wf).is_empty());
    }

    /// Ключ объявлен двумя агентами с разными схемами — какое поле увидит
    /// рантайм, статически неизвестно; проверка молчит, а не угадывает.
    #[test]
    fn conflicting_schemas_for_one_key_are_skipped() {
        let schema = r#"{
            "agents": {
                "a/one": { "key": "decision", "value": { "type": "string", "enum": ["x"] } },
                "a/two": { "key": "decision", "value": { "type": "string", "enum": ["y"] } }
            }
        }"#;
        let root = workspace_with_schema("ambiguous", schema);
        let wf = parse(&graph_yaml("decision", "", &["x"], None), &root.join("work"));
        assert!(collect_signal_router_diagnostics(&wf).is_empty());
    }

    /// Проводка: непокрытый enum — отказ загрузки (граф не выглядит рабочим),
    /// полный — грузится.
    #[test]
    fn loader_rejects_graph_with_uncovered_router() {
        let root = workspace("loader");
        let broken = write_graph(
            &root,
            &graph_yaml("decision", "next_step", &["immerse"], None),
        );
        let error = discover_workflow_file(&broken).expect_err("непокрытый enum — отказ загрузки");
        assert!(error.contains("signal_router"), "нет имени типа ноды: {error}");
        assert!(error.contains("router"), "нет id ноды: {error}");
        assert!(error.contains("deepen"), "нет непокрытого значения: {error}");

        let valid = write_graph(
            &root,
            &graph_yaml("decision", "next_step", &["immerse", "deepen"], None),
        );
        assert!(discover_workflow_file(&valid).expect("полное покрытие грузится").is_some());
    }

    /// Проводка `save_workflow`: граф из строки не знает своей папки —
    /// окружение сигналов берётся от пути сохранения.
    #[test]
    fn string_parsed_graph_is_checked_at_its_path() {
        let root = workspace("located");
        let path = root.join("work").join("test_flow.yaml");
        let yaml = graph_yaml("decision", "next_step", &["immerse"], None);
        let wf: WorkflowDef = serde_yaml::from_str(&yaml).unwrap();
        assert!(collect_signal_router_diagnostics(&wf).is_empty(), "без папки окружения нет");
        let diagnostics = collect_signal_router_diagnostics_at(&wf, &path);
        assert_eq!(codes(&diagnostics), ["SIGNAL_ROUTER_ENUM_UNCOVERED"]);
    }

    /// Интеграция с редактором: та же проблема видна диагностикой до «Старт».
    #[test]
    fn editor_fidelity_reports_uncovered_router() {
        let root = workspace("editor");
        let yaml = graph_yaml("decision", "next_step", &["immerse"], None);
        let wf = parse(&yaml, &root.join("work"));
        let source: serde_yaml::Value = serde_yaml::from_str(&yaml).unwrap();
        let diagnostics = analyze_workflow_fidelity(&source, &wf).expect("fidelity");
        assert_eq!(
            diagnostics
                .iter()
                .filter(|d| d.code.starts_with("SIGNAL_ROUTER_"))
                .map(|d| d.code.as_str())
                .collect::<Vec<_>>(),
            ["SIGNAL_ROUTER_ENUM_UNCOVERED"]
        );
    }

    /// Боевые графы: оба маршрутизатора без `default` покрывают свой enum
    /// целиком — проверка чистая, редактор без `SIGNAL_ROUTER_*`. Граф читается
    /// напрямую (как `production_graph_has_no_dead_contracts`): загрузчик
    /// audio-gen отклоняет файл по посторонней причине — нативные тулы аудио
    /// без подключённого ядра не регистрируются (P12, не регресс).
    #[test]
    fn production_routers_cover_their_enums() {
        let agents_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../agents");
        for rel in [
            "psychotherapist/transitions/main_conversation_flow.yaml",
            "audio-gen/transitions/audio_gen.yaml",
        ] {
            let path = agents_dir.join(rel);
            assert!(path.exists(), "боевой граф не найден: {}", path.display());
            let source = fs::read_to_string(&path).expect("боевой YAML прочитать");
            let wf = parse(&source, path.parent().unwrap());
            assert!(
                collect_signal_router_diagnostics(&wf).is_empty(),
                "боевой граф {rel}: маршрутизатор без default с неполным покрытием"
            );
            let source_value: serde_yaml::Value =
                serde_yaml::from_str(&source).expect("боевой YAML");
            let diagnostics = analyze_workflow_fidelity(&source_value, &wf).expect("fidelity");
            assert!(
                !diagnostics.iter().any(|d| d.code.starts_with("SIGNAL_ROUTER_")),
                "боевой граф {rel}: ложная диагностика {:?}",
                diagnostics
                    .iter()
                    .filter(|d| d.code.starts_with("SIGNAL_ROUTER_"))
                    .collect::<Vec<_>>()
            );
        }
    }

    /// Проводка на боевом графе психотерапевта: загрузчик проходит новую
    /// проверку и грузит его.
    #[test]
    fn production_psychotherapist_graph_loads() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../agents/psychotherapist/transitions/main_conversation_flow.yaml");
        assert!(discover_workflow_file(&path).expect("боевой граф грузится").is_some());
    }

    /// Рантайм и статическая проверка читают значение сигнала одной функцией
    /// (`signal_scalar_to_route_key`): ключ, который проверка требует от
    /// кейсов, — тот, по которому рантайм реально уходит в `to`. String и Bool
    /// (в том числе скалярный сигнал с пустым `field`) совпадают; Number и
    /// Object рантайм не читает — `default`, а проверка видит их JSON-текст.
    #[test]
    fn runtime_and_static_check_read_the_signal_alike() {
        use super::super::nodes::{resolve_signal_route, signal_scalar_to_route_key};
        use super::super::parser::PriorityCase;
        use serde_json::json;

        fn router(field: &str, keys: &[&str]) -> NodeDef {
            NodeDef {
                signal_name: Some("sig".into()),
                field: Some(field.into()),
                cases_priority: Some(
                    keys.iter()
                        .map(|key| PriorityCase {
                            key: (*key).into(),
                            to: "hit".into(),
                        })
                        .collect(),
                ),
                default: Some("fallback".into()),
                ..Default::default()
            }
        }

        let scalars = [
            (json!({"step": "deepen"}), "step", "deepen"),
            (json!({"e3": true}), "e3", "true"),
            (json!({"e3": false}), "e3", "false"),
            (json!("immerse"), "", "immerse"),
            (json!(true), "", "true"),
        ];
        for (signal, field, key) in scalars {
            assert_eq!(
                signal_scalar_to_route_key(&signal, field).as_deref(),
                Some(key),
                "сигнал {signal}, поле «{field}»"
            );
            let scalar = if field.is_empty() {
                &signal
            } else {
                &signal[field]
            };
            assert_eq!(runtime_form(scalar), key, "значение из схемы: {scalar}");
            let bus = HashMap::from([("sig".to_string(), signal.clone())]);
            assert_eq!(
                resolve_signal_route(&router(field, &[key]), &bus),
                (key.to_string(), Some("hit".into())),
                "рантайм-маршрут: сигнал {signal}, поле «{field}»"
            );
        }

        let unreadable = [
            (json!({"n": 5}), "n"),
            (json!({"o": {"a": 1}}), "o"),
            (json!({"l": [1, 2]}), "l"),
            (json!({"z": null}), "z"),
            (json!({"s": "x"}), "missing"),
            (json!(5), ""),
            (json!(null), ""),
        ];
        for (signal, field) in unreadable {
            assert_eq!(
                signal_scalar_to_route_key(&signal, field),
                None,
                "сигнал {signal}, поле «{field}»: рантайм обязан быть нечитаемым"
            );
            let bus = HashMap::from([("sig".to_string(), signal.clone())]);
            assert_eq!(
                resolve_signal_route(&router(field, &["5", "{\"a\":1}", "[1,2]", "null"]), &bus),
                (String::new(), Some("fallback".into())),
                "сигнал {signal}, поле «{field}»: только default"
            );
        }
    }
}
