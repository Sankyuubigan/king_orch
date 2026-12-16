//! Тесты прогона агента: общие хелперы и группы тестов.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), имена и
//! содержимое тестов не менялись.

use super::super::*;
use super::*;
use std::fs;
use std::path::{Path, PathBuf};

mod compaction_tests;
mod llm_context_tests;
mod llm_fact_tests;
mod prompt_tests;
mod research_tests;
mod spill_tests;
mod todo_tests;
mod verdicts_tests;

fn make_agent(id: &str, system_prompt: &str) -> AgentProfile {
    AgentProfile {
        id: id.to_string(),
        name: id.to_string(),
        description: String::new(),
        system_prompt: system_prompt.to_string(),
        mode: "worker".to_string(),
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

fn parse_wf(yaml: &str) -> WorkflowDef {
    serde_yaml::from_str(yaml).expect("Не удалось распарсить тестовый workflow")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn real_agent(id: &str) -> AgentProfile {
    let agents_dir = workspace_root().join("agents");
    let agents = load_agents(&agents_dir).expect("агенты должны загрузиться из agents/");
    crate::domain::agent_manager::resolve_agent(&agents, None, id)
        .unwrap_or_else(|e| panic!("{}", e))
        .clone()
}

fn synthetic_text(length: usize) -> String {
    "Проверка расчёта контекста с историей сообщений. "
        .chars()
        .cycle()
        .take(length)
        .collect()
}
