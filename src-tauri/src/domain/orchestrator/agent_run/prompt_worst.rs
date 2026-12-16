//! Worst-case промпт графа, резолв mmproj и корень spill-файлов.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

/// SSOT-предикат резолва mmproj оркестратором (PRP 04.11.26, Шаг 3):
/// проектор нужен, когда в графе есть vision-агент, картинки реально в
/// контексте (текущий запрос или история), движок локальный и mmproj ещё не
/// поднят api-фолбэком. Без картинок в контексте проектор не поднимаем
/// (~2.4 ГБ VRAM впустую), в облаке mmproj-механика не существует.
pub(crate) fn mmproj_resolve_needed(
    any_vision_agent: bool,
    mmproj_resolved: bool,
    images_in_context: bool,
    is_cloud: bool,
) -> bool {
    !is_cloud && any_vision_agent && !mmproj_resolved && images_in_context
}

/// Режим графа: системный промпт самого «тяжёлого» агента графа (worst-case).
/// Пиковая VRAM определяется одним LLM-вызовом (движок работает последовательно),
/// поэтому берём агента с самым длинным системным промптом. Sub-workflow узлы
/// намеренно НЕ раскрываются — считаем только текущий граф.
///
/// Собирается ТАК ЖЕ, как в run_agent_node (SSOT): инструменты (builtin + агентские)
/// и [КРИТИЧЕСКОЕ ОГРАНИЧЕНИЕ]. Схемы MCP-инструментов доступны только после
/// запуска серверов (рантайм), поэтому для них оценка — нижняя граница; точная
/// подгонка истории — после старта движка через /tokenize (цикл обрезки).
pub fn build_worst_agent_prompt(
    agents: &[AgentProfile],
    wf: &WorkflowDef,
    history: &[ChatMessage],
) -> (String, bool) {
    let worst = wf
        .nodes
        .iter()
        .filter(|n| n.node_type == NodeType::LlmWorker)
        .filter_map(|n| n.agent.as_deref())
        .filter_map(|aid| {
            crate::domain::workflow_engine::parser::resolve_agent_in_workflow(agents, wf, aid).ok()
        })
        .map(|agent| {
            let mut tools = runtime::builtin_tools();
            tools.extend(runtime::agent_code_tool_schemas(agent));
            tools.extend(crate::infra::image_tool_schemas(&agent.tools));
            tools.extend(crate::infra::video_tool_schemas(&agent.tools));
            tools.extend(crate::infra::mesh_tool_schemas(&agent.tools));
            tools.extend(crate::infra::rig_tool_schemas(&agent.tools));
            tools.extend(crate::infra::excel_tool_schemas(&agent.tools));
            tools.extend(crate::infra::ffmpeg_tool_schemas(&agent.tools));
            tools.extend(crate::infra::refmod_tool_schemas(&agent.tools));
            tools.extend(crate::infra::diag_tool_schemas(&agent.tools));
            tools.extend(crate::infra::web_tool_schemas(&agent.tools));
            tools.extend(crate::infra::research_tool_schemas(&agent.tools));
            tools.extend(crate::infra::assist_tool_schemas(&agent.tools));
            tools.extend(crate::infra::fetch_tool_schemas(&agent.tools));
            tools.extend(crate::infra::browser_tool_schemas(&agent.tools));
            tools.extend(crate::infra::youtube_tool_schemas(&agent.tools));
            let has_tools = !agent.tools.is_empty() || !agent.mcp_servers.is_empty();
            let mut sp =
                build_system_prompt(agent, history, has_tools, &tools, 2048, None, false, false, false);
            sp.push_str("\n\n");
            sp.push_str(prompt::CRITICAL_LIMIT_BLOCK);
            (sp, has_tools)
        })
        .max_by_key(|(sp, _)| sp.chars().count());

    // Граф без llm_worker-узлов → пустой системный промпт (посчитаются только история + сообщение)
    worst.unwrap_or_else(|| (String::new(), false))
}

/// Корень spill-файлов (крупные результаты инструментов, вынесенные с диска).
pub(crate) fn spill_root_dir() -> std::path::PathBuf {
    crate::infra::paths::cache_dir().join("spill")
}
