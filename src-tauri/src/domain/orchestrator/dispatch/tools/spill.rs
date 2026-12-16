//! Группа `read_spill` — встроенная дочитка больших результатов инструментов.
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
    pub(super) fn try_handle_spill(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if tool_name != "read_spill" {
            return None;
        }
        let tool_output;
        let mut tool_succeeded = false;
        // Встроенный инструмент дочитки больших результатов инструментов.
        let p = arguments
            .get("path")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let offset = arguments.get("offset").and_then(|v| v.as_u64()).unwrap_or(1) as usize;
        let limit = arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(16000) as usize;
        match read_spill_file(&p, offset, limit) {
            Ok(content) => {
                tool_output = Some(content);
                tool_succeeded = true;
            }
            Err(e) => {
                tool_output = Some(format!("Ошибка read_spill: {}", e));
            }
        }
        Some((
            tool_output.unwrap_or_else(|| format!("Ошибка: Инструмент '{}' не найден.", tool_name)),
            true,
            tool_succeeded,
        ))
    }
}
