//! Группа инструментов кодинга (SSOT в `infra::tools::all_tools`): read/grep/
//! glob/list_directory (read-only, авто) + write/edit/bash (мутаторы).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::super::*;
use serde_json::Value;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    pub(super) fn try_handle_code(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if !crate::infra::tools::is_code_tool_reference(tool_name) {
            return None;
        }
        let tool_output;
        let mut tool_succeeded = false;
        // 🛠 Инструменты кодинга (SSOT в infra::tools::all_tools): read/grep/glob/
        // list_directory (read-only, авто) + write/edit/bash (мутаторы: внутри
        // корня — авто, вне — плашка пользователя). Перед MCP-поиском.
        // Capability-проверка (дефенс-ин-депс): агент может вызвать ТОЛЬКО
        // тулы, которые ему выданы в промпт (all_tools). code_read-агент не
        // должен получить write_file/edit_file/bash даже если модель
        // «угадала» имя — пустой промпт не должен вскрывать capability.
        let granted = crate::infra::tools::is_tool_granted(&self.all_tools, tool_name);
        if !granted {
            tool_output = Some(format!(
                "Ошибка '{}': инструмент недоступен агенту '{}' (не выдан в capabilities; вероятно, у агента только code_read, а {} — мутатор).",
                tool_name, self.agent.id, tool_name
            ));
        } else {
            let code_ctx = crate::infra::ToolCtx {
                workspace_root: &self.workspace_root,
                write_root: &self.write_root,
                write_outside: self.write_outside,
                session_id: &self.session_id,
                approver: &self.approver,
                agent_id: &self.agent.id,
                bins_dir: self.bins_dir,
                image_artifacts: None,
            };
            match crate::infra::tools::execute_tool(tool_name, arguments, &code_ctx) {
                Ok(res) => {
                    tool_output = Some(res);
                    tool_succeeded = true;
                    crate::infra::event_bus::global_bus().publish(
                        crate::infra::event_bus::AgentEvent::ToolCall {
                            agent: self.agent.id.clone(),
                            tool: tool_name.to_string(),
                        },
                    );
                }
                Err(e) => {
                    tool_output = Some(format!("Ошибка '{}': {}", tool_name, e));
                }
            }
        }
        Some((
            tool_output.unwrap_or_else(|| format!("Ошибка: Инструмент '{}' не найден.", tool_name)),
            true,
            tool_succeeded,
        ))
    }
}
