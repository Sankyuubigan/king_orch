//! Валидация ВСЕХ ссылок графа на агентов: `agent`, `inject_response`,
//! `inject_response_required`, `required`, `group.fused_agent`.
//!
//! # Зачем
//!
//! До 01.12.2026 загрузчик проверял только `agent` и `inject_response` (через
//! `inject_response_check` — и то лишь «frontend в инжекте»), а `required:`
//! не проверялся вообще. Из-за этого 16 сломанных ссылок (`quick_finder` вместо
//! `backend/quick_finder`, кросс-командные ссылки `coder` → `research`) жили в
//! боевых графах без единого предупреждения: `aggregate_reports` печатал
//! `[отчёт не найден]` прямо в чат. Класс «ссылка не резолвится» обязан ловиться
//! при загрузке/сохранении графа, а не в рантайме.
//!
//! Проверка идёт через тот же `resolve_agent_in_workflow`, что и боевой вызов
//! ноды: валидация не может разойтись с рантаймом в трактовке ссылки.

use super::editor_fidelity::GraphDiagnostic;
use super::parser::{resolve_agent_in_workflow, WorkflowDef};
use crate::domain::agent_manager::AgentProfile;

/// Ссылка `agent:`/`fused_agent:` не резолвится в каталоге агентов.
pub const CODE_AGENT_REF_UNRESOLVED: &str = "AGENT_REF_UNRESOLVED";
/// Ссылка `inject_response`/`inject_response_required` не резолвится.
pub const CODE_INJECT_REF_UNRESOLVED: &str = "INJECT_REF_UNRESOLVED";
/// Ссылка `required:` (system_condition) не резолвится.
pub const CODE_REQUIRED_REF_UNRESOLVED: &str = "REQUIRED_REF_UNRESOLVED";
/// Жёсткая зависимость объявлена, но отсутствует в `inject_response`.
pub const CODE_INJECT_REQUIRED_NOT_IN_INJECT: &str = "INJECT_REQUIRED_NOT_IN_INJECT";

fn trimmed(list: &[String]) -> Vec<&str> {
    list.iter()
        .map(|r| r.trim())
        .filter(|r| !r.is_empty())
        .collect()
}

/// Все нарушения ссылок графа. Пустой вектор — ссылки согласованы с каталогом.
///
/// `agents` — каталог агентов (`load_agents`). Пустой каталог (стенд/временный
/// воркспейс без агентов) даёт пустой результат: проверять не по чему, а
/// ссылки стендов легально указывают на внешних авторов.
pub fn collect_ref_diagnostics(
    workflow: &WorkflowDef,
    agents: &[AgentProfile],
) -> Vec<GraphDiagnostic> {
    if agents.is_empty() {
        return Vec::new();
    }

    let mut diagnostics = Vec::new();
    for node in &workflow.nodes {
        let mut report = |code: &str, field: &str, reference: &str, error: String| {
            diagnostics.push(GraphDiagnostic {
                code: code.to_string(),
                location: format!("nodes[id={}].{}", node.id, field),
                message: format!("'{}': {}", reference, error),
            });
        };

        if let Some(reference) = node
            .agent
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            if let Err(e) = resolve_agent_in_workflow(agents, workflow, reference) {
                report(CODE_AGENT_REF_UNRESOLVED, "agent", reference, e.to_string());
            }
        }

        for (field, list) in [
            ("inject_response", node.inject_response.as_deref()),
            (
                "inject_response_required",
                node.inject_response_required.as_deref(),
            ),
        ] {
            let Some(list) = list else { continue };
            for reference in trimmed(list) {
                if let Err(e) = resolve_agent_in_workflow(agents, workflow, reference) {
                    report(CODE_INJECT_REF_UNRESOLVED, field, reference, e.to_string());
                }
            }
        }

        // `required:` (system_condition) — тот же строгий резолв: иначе
        // `aggregate_reports`/`has_reports` ищут отчёт по несуществующему автору.
        if let Some(list) = node.required.as_deref() {
            for reference in trimmed(list) {
                if let Err(e) = resolve_agent_in_workflow(agents, workflow, reference) {
                    report(CODE_REQUIRED_REF_UNRESOLVED, "required", reference, e.to_string());
                }
            }
        }

        // Жёсткая зависимость обязана быть в общем списке инжекта: иначе её
        // никто не подставит, и fail-closed узел упадёт на ровном месте.
        if let Some(required) = node.inject_response_required.as_deref() {
            let injected = node
                .inject_response
                .as_deref()
                .map(trimmed)
                .unwrap_or_default();
            for reference in trimmed(required) {
                if !injected.contains(&reference) {
                    report(
                        CODE_INJECT_REQUIRED_NOT_IN_INJECT,
                        "inject_response_required",
                        reference,
                        "обязательная ссылка отсутствует в inject_response — инжект её не \
                         подставит"
                            .to_string(),
                    );
                }
            }
        }
    }

    for group in &workflow.groups {
        if let Some(reference) = group
            .fused_agent
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
        {
            if let Err(e) = resolve_agent_in_workflow(agents, workflow, reference) {
                diagnostics.push(GraphDiagnostic {
                    code: CODE_AGENT_REF_UNRESOLVED.to_string(),
                    location: format!("groups[id={}].fused_agent", group.id),
                    message: format!("'{}': {}", reference, e),
                });
            }
        }
    }

    diagnostics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::workflow_engine::parser::{
        NodeDef, NodeType, WorkflowDef,
    };

    fn agent(id: &str) -> AgentProfile {
        AgentProfile {
            id: id.to_string(),
            name: id.to_string(),
            description: String::new(),
            system_prompt: String::new(),
            mode: "agent".to_string(),
            mcp_servers: Vec::new(),
            subagents: Vec::new(),
            folder: None,
            tools: Vec::new(),
            current_date: false,
            temperature: None,
            vision: false,
            think_budget_chars: None,
            disable_reasoning: false,
            require_tool_call: false,
            visible: true,
        }
    }

    fn workflow(nodes: Vec<NodeDef>) -> WorkflowDef {
        WorkflowDef {
            name: "fixture".to_string(),
            description: None,
            visible: true,
            file_stem: "fixture".to_string(),
            parent_dir: String::new(),
            team: Some("research".to_string()),
            config: None,
            entry: None,
            strategy: None,
            groups: Vec::new(),
            nodes,
            edges: Vec::new(),
        }
    }

    #[test]
    fn local_required_ref_must_resolve() {
        let wf = workflow(vec![NodeDef {
            id: "final_quick".to_string(),
            node_type: NodeType::SystemCondition,
            action: Some("aggregate_and_output".to_string()),
            required: Some(vec!["quick_finder".to_string()]),
            ..NodeDef::default()
        }]);
        let agents = vec![agent("research/backend/quick_finder")];
        let diags = collect_ref_diagnostics(&wf, &agents);
        assert_eq!(diags.len(), 1, "{:?}", diags);
        assert_eq!(diags[0].code, CODE_REQUIRED_REF_UNRESOLVED);
        assert!(diags[0].message.contains("quick_finder"));
    }

    #[test]
    fn resolved_refs_are_clean() {
        let wf = workflow(vec![NodeDef {
            id: "final_quick".to_string(),
            node_type: NodeType::SystemCondition,
            action: Some("aggregate_and_output".to_string()),
            required: Some(vec!["backend/quick_finder".to_string()]),
            ..NodeDef::default()
        }]);
        let agents = vec![agent("research/backend/quick_finder")];
        assert!(collect_ref_diagnostics(&wf, &agents).is_empty());
    }

    #[test]
    fn inject_required_must_be_declared_in_inject() {
        let wf = workflow(vec![NodeDef {
            id: "call_collector".to_string(),
            node_type: NodeType::LlmWorker,
            agent: Some("frontend/data_collector".to_string()),
            inject_response: Some(vec!["backend/validator".to_string()]),
            inject_response_required: Some(vec!["backend/decomposer".to_string()]),
            ..NodeDef::default()
        }]);
        let agents = vec![
            agent("research/frontend/data_collector"),
            agent("research/backend/validator"),
            agent("research/backend/decomposer"),
        ];
        let diags = collect_ref_diagnostics(&wf, &agents);
        assert_eq!(diags.len(), 1, "{:?}", diags);
        assert_eq!(diags[0].code, CODE_INJECT_REQUIRED_NOT_IN_INJECT);
    }

    #[test]
    fn empty_catalog_skips_validation() {
        // Стенд/временный воркспейс без агентов: ссылки внешние, проверять не по чему.
        let wf = workflow(vec![NodeDef {
            id: "x".to_string(),
            node_type: NodeType::LlmWorker,
            agent: Some("external".to_string()),
            ..NodeDef::default()
        }]);
        assert!(collect_ref_diagnostics(&wf, &[]).is_empty());
    }
}
