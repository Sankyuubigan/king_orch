//! Валидация `inject_response`: мёртвые связи (frontend-агенты) запрещены графом.
//!
//! # Зачем отдельный чек, а не рантайм-гвард
//!
//! `inject_response` — канал **бэкенд-отчётов** (`thought`): того, чего нет в истории
//! чата. Ответы фронтенд-агентов (`output_type: frontend`, legacy `message`) и так
//! попадают в историю сессии, которая инжектится каждому `llm_worker` автоматически
//! (оркестратор), — подставлять их в блок «ОТВЕТЫ КОЛЛЕГ» значит дублировать.
//!
//! До 27.11.2026 это правило жило в рантайме (`reports.rs::build_injected_reports`):
//! frontend-агент молча вырезался с `log::warn!`. Проблема — конфиг графа врал о
//! реальной топологии: в YAML ссылка есть, в промпт не попадает, и никто не замечал
//! (мёртвые `synthesizer` в `call_validator` / `call_shadow_worker` жили месяцами).
//!
//! Теперь ошибка ловится ДО запуска: чек встроен в `analyze_workflow_fidelity`
//! (диагностика редактора), в `discover_workflow_file` (боевая загрузка — граф не
//! грузится) и в `save_workflow` (сохранение — отказ записи). Мёртвая связь
//! становится физически невозможной, а не «реже встречающейся» (§00.2).
//!
//! # Что НЕ проверяется
//!
//! Имена, которых нет среди нод графа (`inject_response` может ссылаться на внешнего
//! автора — стенды замеров, `&[]`), не режутся: разрешение имён — отдельный гейт
//! `parser::all_workflow_graph_agent_refs_resolve`. Здесь проверяется ровно одно:
//! агент **объявлен нодой графа** и эта нода публикуется в чат.

use std::collections::HashMap;

use super::editor_fidelity::GraphDiagnostic;
use super::parser::WorkflowDef;

/// Код диагностики: в `inject_response` указан frontend-агент.
pub const CODE_FRONTEND_IN_INJECT: &str = "INJECT_RESPONSE_FRONTEND_AGENT";

/// Найти мёртвые связи `inject_response`: агенты, чьи ответы и так в истории чата.
///
/// Читает КАНОНИЗИРОВАННЫЙ `output_type` из `WorkflowDef` (legacy `message`
/// канонизируется в `frontend` при десериализации — `parser::canonical_output_type`),
/// поэтому сырой YAML с legacy-именем тоже ловится.
pub fn collect_inject_response_diagnostics(workflow: &WorkflowDef) -> Vec<GraphDiagnostic> {
    // agent → публикуется ли в чат. Несколько нод могут ссылаться на одного агента
    // (frontend-нода и backend-нода одного агента в одном графе — теоретически):
    // публикация в чат — свойство АГЕНТА в рамках графа, поэтому `true` побеждает
    // (осторожная сторона: если хоть одна нода публикует в чат, инжект продублирует).
    let mut publishes: HashMap<&str, bool> = HashMap::new();
    for node in &workflow.nodes {
        let Some(agent) = node.agent.as_deref().map(str::trim).filter(|a| !a.is_empty()) else {
            continue;
        };
        let entry = publishes.entry(agent).or_insert(false);
        *entry = *entry || node.publishes_to_chat();
    }

    let mut diagnostics = Vec::new();
    for node in &workflow.nodes {
        let Some(refs) = node.inject_response.as_ref() else {
            continue;
        };
        for reference in refs {
            let agent = reference.trim();
            if agent.is_empty() {
                continue;
            }
            // Имя не разрешено нодами графа — не наша зона (стенды/внешние авторы).
            if publishes.get(agent) != Some(&true) {
                continue;
            }
            diagnostics.push(GraphDiagnostic {
                code: CODE_FRONTEND_IN_INJECT.to_string(),
                location: format!("nodes[id={}].inject_response", node.id),
                message: format!(
                    "агент '{}' — frontend (output_type: frontend): его ответ уже в истории чата, \
                     которая инжектится каждому агенту автоматически; инжект продублировал бы \
                     историю. Уберите ссылку из inject_response или переведите узел на \
                     output_type: backend, если нужен внутренний отчёт",
                    agent
                ),
            });
        }
    }

    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::workflow_engine::parser::{
        parse_workflow_file, NodeDef, NodeType, WorkflowDef,
    };
    use std::path::Path;

    fn node(id: &str, agent: &str, output_type: Option<&str>, inject: Option<&[&str]>) -> NodeDef {
        NodeDef {
            id: id.to_string(),
            node_type: NodeType::LlmWorker,
            agent: Some(agent.to_string()),
            output_type: output_type.map(ToOwned::to_owned),
            inject_response: inject.map(|refs| refs.iter().map(|r| r.to_string()).collect()),
            ..NodeDef::default()
        }
    }

    fn workflow(nodes: Vec<NodeDef>) -> WorkflowDef {
        // `WorkflowDef` не реализует `Default` (у него обязательные поля контракта),
        // поэтому фикстура строится явно — ровно те поля, которые чек читает.
        WorkflowDef {
            name: "fixture".to_string(),
            description: None,
            visible: true,
            file_stem: "fixture".to_string(),
            parent_dir: String::new(),
            team: None,
            config: None,
            entry: None,
            strategy: None,
            groups: Vec::new(),
            nodes,
            edges: Vec::new(),
        }
    }

    #[test]
    fn frontend_agent_in_inject_is_reported() {
        let wf = workflow(vec![
            node("call_synth", "synth", Some("frontend"), None),
            node(
                "call_validator",
                "validator",
                Some("backend"),
                Some(&["synth"]),
            ),
        ]);
        let diagnostics = collect_inject_response_diagnostics(&wf);
        assert_eq!(diagnostics.len(), 1, "{:?}", diagnostics);
        assert_eq!(diagnostics[0].code, CODE_FRONTEND_IN_INJECT);
        assert_eq!(diagnostics[0].location, "nodes[id=call_validator].inject_response");
        assert!(
            diagnostics[0].message.contains("synth"),
            "в сообщении обязан быть агент: {}",
            diagnostics[0].message
        );
    }

    #[test]
    fn backend_agent_in_inject_is_clean() {
        let wf = workflow(vec![
            node("call_validator", "validator", Some("backend"), None),
            node(
                "call_synth",
                "synth",
                Some("backend"),
                Some(&["validator"]),
            ),
        ]);
        assert!(collect_inject_response_diagnostics(&wf).is_empty());
    }

    #[test]
    fn unresolved_agent_is_not_reported() {
        // Стенды замеров ссылаются на автора, которого нет нодой графа.
        let wf = workflow(vec![node(
            "call_validator",
            "validator",
            Some("backend"),
            Some(&["external_author"]),
        )]);
        assert!(
            collect_inject_response_diagnostics(&wf).is_empty(),
            "неразрешённое имя — не зона этого чека"
        );
    }

    #[test]
    fn default_output_type_is_backend() {
        // Дефолт поля (None) — backend, не фронтенд: ссылка легальна.
        let wf = workflow(vec![
            node("call_a", "a", None, None),
            node("call_b", "b", Some("backend"), Some(&["a"])),
        ]);
        assert!(collect_inject_response_diagnostics(&wf).is_empty());
    }

    #[test]
    fn legacy_message_output_type_is_canonicalized_and_reported() {
        // Legacy `output_type: message` канонизируется в `frontend` при
        // десериализации — валидатор обязан это видеть (сырой YAML соврал бы).
        let yaml = r#"
name: legacy
nodes:
  - id: call_synth
    type: llm_worker
    agent: synth
    output_type: message
  - id: call_validator
    type: llm_worker
    agent: validator
    output_type: backend
    inject_response:
      - synth
edges:
  - from: call_synth
    to: call_validator
"#;
        // Временный каталог без `tempfile` (крейта в зависимостях нет) — приём
        // `signal_consumer_check::temp_signals_workspace`: уникальный по pid.
        let dir = std::env::temp_dir().join(format!(
            "ko_inject_check_legacy_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tempdir");
        let path = dir.join("legacy.yaml");
        std::fs::write(&path, yaml).expect("запись фикстуры");
        let wf = parse_workflow_file(&path).expect("парсинг фикстуры");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(
            wf.nodes[0].output_type.as_deref(),
            Some("frontend"),
            "legacy message обязан канонизироваться в frontend"
        );
        let diagnostics = collect_inject_response_diagnostics(&wf);
        assert_eq!(diagnostics.len(), 1, "{:?}", diagnostics);
        assert_eq!(diagnostics[0].code, CODE_FRONTEND_IN_INJECT);
    }

    #[test]
    fn agent_that_is_frontend_in_any_node_counts_as_frontend() {
        // Осторожная сторона: если агент публикуется в чат хотя бы одной нодой,
        // инжект его отчёта продублирует историю.
        let wf = workflow(vec![
            node("call_a_front", "a", Some("frontend"), None),
            node("call_a_back", "a", Some("backend"), None),
            node("call_b", "b", Some("backend"), Some(&["a"])),
        ]);
        assert_eq!(collect_inject_response_diagnostics(&wf).len(), 1);
    }

    /// Поверхность редактора: чек обязан быть виден через `analyze_workflow_fidelity`
    /// (иначе диагностика не доедет до UI и автор графа узнает о мёртвой связи
    /// только по отказу загрузки).
    #[test]
    fn editor_fidelity_surfaces_the_diagnostic() {
        use super::super::editor_fidelity::analyze_workflow_fidelity;

        let yaml = r#"
name: editor
entry: call_validator
nodes:
  - id: call_synth
    type: llm_worker
    agent: synth
    output_type: frontend
  - id: call_validator
    type: llm_worker
    agent: validator
    output_type: backend
    inject_response:
      - synth
edges:
  - from: call_synth
    to: call_validator
"#;
        let source: serde_yaml::Value = serde_yaml::from_str(yaml).expect("YAML");
        let wf: WorkflowDef = serde_yaml::from_value(source.clone()).expect("workflow");
        let diagnostics = analyze_workflow_fidelity(&source, &wf).expect("анализ");
        assert!(
            diagnostics.iter().any(|d| d.code == CODE_FRONTEND_IN_INJECT),
            "редактор обязан показать {}: {:?}",
            CODE_FRONTEND_IN_INJECT,
            diagnostics.iter().map(|d| d.code.as_str()).collect::<Vec<_>>()
        );
    }

    /// Гейт Г1 (PRP 27.11.26): боевые графы обязаны проходить чек с нулём диагностик.
    ///
    /// Список графов задан ЯВНО, а не через `load_workflows`: после fail-fast в
    /// `discover_workflow_file` нарушающий граф просто не попал бы в результат
    /// загрузки, и перебор загруженного выглядел бы зелёным при мёртвой связи в
    /// файле. `parse_workflow_file` не валидирует inject — поэтому чек видит файл
    /// как есть (тот же приём, что `PRODUCTION_GRAPHS` в `parser::tests`).
    #[test]
    fn production_graphs_have_clean_inject_response() {
        const PRODUCTION_GRAPHS: &[&str] = &[
            "agents/psychotherapist/transitions/main_conversation_flow.yaml",
            "agents/coder/transitions/analyst-team.yaml",
            "agents/coder/transitions/coding-team.yaml",
            "agents/research/transitions/search-specialist.yaml",
            "agents/image-gen/transitions/image-gen-flow.yaml",
            "agents/excel/transitions/excel-flow.yaml",
            "agents/refmod/transitions/refmod-flow.yaml",
            "agents/3d-gen/transitions/mesh-gen-flow.yaml",
            "agents/diagnostics/transitions/diagnostics-flow.yaml",
            "agents/tarot-master/transitions/tarot_master.yaml",
            "agents/astrologist/transitions/astrologist.yaml",
            "agents/video-editor/transitions/video-edit-flow.yaml",
        ];
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        for rel in PRODUCTION_GRAPHS {
            let path = root.join(rel);
            assert!(path.exists(), "Файл графа не найден: {:?}", path);
            let wf = parse_workflow_file(&path)
                .unwrap_or_else(|e| panic!("Парсинг {:?} не удался: {}", path, e));
            let diagnostics = collect_inject_response_diagnostics(&wf);
            assert!(
                diagnostics.is_empty(),
                "граф '{}': мёртвые связи inject_response: {:?}",
                rel,
                diagnostics
            );
        }
    }
}
