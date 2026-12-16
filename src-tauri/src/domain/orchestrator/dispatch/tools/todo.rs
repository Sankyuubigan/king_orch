//! Группа `todo_write` / `todo_list` — opt-in чек-лист задач (4.1).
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
    pub(super) fn try_handle_todo(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if tool_name != "todo_write" && tool_name != "todo_list" {
            return None;
        }
        let tool_output;
        let tool_succeeded;
        // 4.1: opt-in чек-лист задач (доступен только агентам coder/research).
        let result = run_todo_tool(tool_name, arguments, &mut *self.messages, &self.agent.id);
        tool_output = Some(result);
        tool_succeeded = true;
        Some((
            tool_output.unwrap_or_else(|| format!("Ошибка: Инструмент '{}' не найден.", tool_name)),
            true,
            tool_succeeded,
        ))
    }
}
