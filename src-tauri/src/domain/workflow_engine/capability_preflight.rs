//! Pre-flight capability-статус графа (PRP 261128_0153 §B3).
//!
//! Источник потребности — агенты, которых граф реально вызывает
//! (llm_worker.agent → AgentProfile.tools → caps тулов).
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use platform_contract::capability::{Capability, CapabilityId, FeatureStatus};

use super::editor_fidelity::GraphDiagnostic;
use super::parser::{NodeType, WorkflowDef};

use crate::domain::agent_manager::{load_agents, AgentProfile};

/// Диагностика capability-статуса графа: union требуемых caps всех тулов
/// агентов, вызываемых llm_worker-нодами, против снапшота реестра.
///
/// Честные пропуски (не «всё доступно», а «судить нечем»): снапшота нет;
/// граф вне дерева агентов; агент ноды не найден (его чеки — в других
/// диагностиках). Итог по FeatureStatus::derive: Available → диагностики нет;
/// Degraded{missing} → CAPABILITY_DEGRADED; Unavailable → CAPABILITY_UNAVAILABLE.
pub fn collect_capability_status_diagnostics(workflow: &WorkflowDef) -> Vec<GraphDiagnostic> {
    collect_capability_status_diagnostics_with(
        workflow,
        crate::infra::capabilities::snapshot(),
    )
}

/// Ядро с явным реестром: тесты — синтетические реестры без глобального стейта
/// (cargo test параллелен; глобальный снапшот трогать нельзя).
pub fn collect_capability_status_diagnostics_with(
    workflow: &WorkflowDef,
    registry: Option<&platform_contract::capability::CapabilityRegistry>,
) -> Vec<GraphDiagnostic> {
    let Some(registry) = registry else {
        return Vec::new();
    };
    let Some(agents_root) = agents_root_of(workflow) else {
        return Vec::new();
    };
    let agents = match load_agents(&agents_root) {
        Ok(agents) => agents,
        Err(_) => return Vec::new(),
    };
    let by_id: HashMap<&str, &AgentProfile> = agents
        .iter()
        .map(|agent| (agent.id.as_str(), agent))
        .collect();
    let mut required: BTreeSet<CapabilityId> = BTreeSet::new();
    let mut affected: Vec<String> = Vec::new();
    for node in &workflow.nodes {
        if node.node_type != NodeType::LlmWorker {
            continue;
        }
        let Some(agent_id) = node.agent.as_deref().map(str::trim).filter(|a| !a.is_empty())
        else {
            continue;
        };
        let Some(profile) = by_id.get(agent_id) else {
            continue;
        };
        for tool_name in &profile.tools {
            let Some(caps) = crate::infra::tool_required_capabilities(tool_name) else {
                continue;
            };
            for cap in caps {
                required.insert(*cap);
            }
            if caps.iter().any(|cap| !registry.get(*cap).is_available()) {
                affected.push(format!("{} (агент {})", node.id, agent_id));
            }
        }
    }
    let required: Vec<CapabilityId> = required.into_iter().collect();
    match registry.status_of(required.iter().copied()) {
        FeatureStatus::Available => Vec::new(),
        FeatureStatus::Degraded { missing } => vec![status_diagnostic(
            "CAPABILITY_DEGRADED",
            registry,
            &missing,
            &affected,
        )],
        FeatureStatus::Unavailable => vec![status_diagnostic(
            "CAPABILITY_UNAVAILABLE",
            registry,
            &required,
            &affected,
        )],
    }
}

/// Диагностика статуса: недоступные caps с человекочитаемыми подсказками
/// из снапшота (Capability::Unavailable.hint) + затронутые ноды.
fn status_diagnostic(
    code: &str,
    registry: &platform_contract::capability::CapabilityRegistry,
    missing: &[CapabilityId],
    affected: &[String],
) -> GraphDiagnostic {
    let mut message = String::from("граф требует возможности, недоступные на этой машине:");
    for cap in missing {
        if let Capability::Unavailable { hint, .. } = registry.get(*cap) {
            message.push_str(&format!("\n- {cap:?}: {hint}"));
        }
    }
    if !affected.is_empty() {
        message.push_str(&format!("\nзатронутые ноды: {}", affected.join(", ")));
    }
    GraphDiagnostic {
        code: code.to_string(),
        location: "workflow".to_string(),
        message,
    }
}

/// Корень дерева агентов из parent_dir графа: парсер пишет туда КАТАЛОГ файла
/// графа (parser.rs:694), agents_root = parent_dir.parent().parent() —
/// «…/agents/<семейство>/transitions» → «…/agents». Граф вне дерева агентов
/// (редакторские графы в app_data) → None: честный пропуск, не «всё доступно».
fn agents_root_of(workflow: &WorkflowDef) -> Option<PathBuf> {
    let dir = PathBuf::from(workflow.parent_dir.trim());
    if dir.as_os_str().is_empty() {
        return None;
    }
    let root = dir.parent()?.parent()?;
    root.is_dir().then(|| root.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    use platform_contract::capability::CapabilityRegistry;
    use std::path::Path;

    fn all_available() -> CapabilityRegistry {
        CapabilityRegistry::build(|_| Capability::Available)
    }

    fn registry_with(missing: &[CapabilityId]) -> CapabilityRegistry {
        CapabilityRegistry::build(|id| {
            if missing.contains(&id) {
                Capability::Unavailable {
                    reason: platform_contract::capability::ReasonCode::NotInstalled,
                    hint: format!("тест: {id:?} недоступен"),
                }
            } else {
                Capability::Available
            }
        })
    }

    /// Фикстура: agents/backend/test_agent.md (tools: generate_image + excel_render)
    /// + transitions/g.yaml с одной llm_worker-нодой на этого агента.
    /// Возвращает распарсенный WorkflowDef (parent_dir — каталог transitions).
    fn fixture(tag: &str) -> WorkflowDef {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test_tmp")
            .join(tag);
        let _ = std::fs::remove_dir_all(&root);
        let agents = root.join("agents");
        let transitions = agents.join("backend").join("transitions");
        std::fs::create_dir_all(&transitions).unwrap();
        std::fs::write(
            agents.join("backend").join("test_agent.md"),
            "---\nname: Тест-агент\ndescription: фикстура\nmode: worker\ntools:\n  generate_image: true\n  excel_render: true\n---\nПромпт фикстуры.\n",
        )
        .unwrap();
        let graph = transitions.join("g.yaml");
        std::fs::write(
            &graph,
            "name: t\nentry: um\nnodes:\n  - id: um\n    type: user_message\n  - id: w\n    type: llm_worker\n    agent: backend/test_agent\nedges: []\n",
        )
        .unwrap();
        crate::domain::workflow_engine::parser::parse_workflow_file(&graph)
            .expect("фикстура парсится")
    }

    #[test]
    fn all_available_means_no_diagnostics() {
        let workflow = fixture("pf_all_ok");
        let diagnostics = collect_capability_status_diagnostics_with(&workflow, Some(&all_available()));
        assert!(diagnostics.is_empty(), "всё доступно → тишина");
    }

    #[test]
    fn missing_media_is_degraded_with_hint() {
        let workflow = fixture("pf_degraded");
        let registry = registry_with(&[CapabilityId::MediaGen]);
        let diagnostics = collect_capability_status_diagnostics_with(&workflow, Some(&registry));
        assert_eq!(diagnostics.len(), 1, "одна диагностика Degraded");
        assert_eq!(diagnostics[0].code, "CAPABILITY_DEGRADED");
        assert_eq!(diagnostics[0].location, "workflow");
        assert!(
            diagnostics[0].message.contains("MediaGen"),
            "текст называет недоступную возможность: {}",
            diagnostics[0].message
        );
        assert!(
            diagnostics[0].message.contains("w (агент backend/test_agent)"),
            "затронутые ноды названы: {}",
            diagnostics[0].message
        );
    }

    #[test]
    fn all_missing_is_unavailable() {
        let workflow = fixture("pf_unavail");
        let registry = registry_with(&[CapabilityId::MediaGen, CapabilityId::LibreOffice]);
        let diagnostics = collect_capability_status_diagnostics_with(&workflow, Some(&registry));
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(diagnostics[0].code, "CAPABILITY_UNAVAILABLE");
    }

    #[test]
    fn empty_parent_dir_skips_honestly() {
        // Граф вне дерева агентов / юнит-фикстура — честный пропуск, не ложное «всё ок».
        let workflow = fixture("pf_skip");
        let mut wf = workflow;
        wf.parent_dir = String::new();
        let diagnostics = collect_capability_status_diagnostics_with(&wf, Some(&all_available()));
        assert!(diagnostics.is_empty());
    }
}
