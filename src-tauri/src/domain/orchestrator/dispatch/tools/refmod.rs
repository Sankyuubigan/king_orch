//! Группа RefMod-инструментов: `refmod_create` (карточка из вложений юзера) и
//! `refmod_edit` (warp/hue/splice → новая карточка; голос IN-PLACE).
//! Источники create — ТОЛЬКО вложения текущего запроса (гейт §00.2).
//! VRAM-suspend не нужен: чистый Rust над PNG-кадрами.
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::super::*;
use crate::domain::orchestrator::vram;
use serde_json::Value;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    pub(super) fn try_handle_refmod(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if !crate::infra::is_refmod_tool(tool_name) {
            return None;
        }
        let mut tool_output = None;
        let mut tool_succeeded = false;
        // 🧩 RefMod-тулы: create (карточка из вложений юзера) / edit (warp/hue/splice
        // → новая карточка). Источники create — ТОЛЬКО вложения текущего запроса
        // (гейт §00.2: диспетчер резолвит source_image_ids → аттачменты; произвольные
        // пути диска структурно недоступны). VRAM-suspend не нужен: чистый Rust над
        // PNG-кадрами, с движком не конфликтует.
        let granted = self
            .all_tools
            .iter()
            .any(|(meta, name, _)| meta == "refmod" && name == tool_name);
        if !granted {
            tool_output = Some(format!(
                "Ошибка '{}': инструмент недоступен агенту '{}'",
                tool_name, self.agent.id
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
                image_artifacts: Some(&self.image_artifacts),
            };
            // refmod_create читает вложения через source_image_ids (шаблон media-ветки);
            // refmod_edit работает только с карточками — вложения не нужны.
            let mut attachments = Vec::new();
            if tool_name == "refmod_create" {
                match self
                    .request_media
                    .resolve_arguments(arguments, &*self.messages)
                {
                    Ok(resolved) => {
                        log::info!(
                            "[REFMOD-TOOL] Resolved source_image_ids for agent '{}': resolved={}",
                            self.agent.id,
                            resolved.len()
                        );
                        attachments = resolved;
                    }
                    Err(error) => {
                        tool_output = Some(vram::tool_error_to_output(
                            tool_name,
                            crate::infra::ToolError::Usage(error),
                        ));
                    }
                }
            }
            // Этап 3: голос — резолв source_audio_ids для create И edit (edit:
            // смена голоса IN-PLACE). Резолвер опционален: нет/[] → Ok(vec![]),
            // обязательность пары решает тул по своей семантике.
            let mut audio_attachments = Vec::new();
            match self
                .request_media
                .resolve_audio_arguments(arguments, &*self.messages)
            {
                Ok(resolved) => {
                    if !resolved.is_empty() {
                        log::info!(
                            "[REFMOD-TOOL] Resolved source_audio_ids for agent '{}': resolved={}",
                            self.agent.id,
                            resolved.len()
                        );
                    }
                    audio_attachments = resolved;
                }
                Err(error) => {
                    tool_output = Some(vram::tool_error_to_output(
                        tool_name,
                        crate::infra::ToolError::Usage(error),
                    ));
                }
            }
            if tool_output.is_none() {
                match crate::infra::execute_refmod_tool(
                    tool_name,
                    arguments,
                    &code_ctx,
                    &attachments,
                    &audio_attachments,
                ) {
                    Some(Ok(result)) => {
                        tool_output = Some(result);
                        tool_succeeded = true;
                        crate::infra::event_bus::global_bus().publish(
                            crate::infra::event_bus::AgentEvent::ToolCall {
                                agent: self.agent.id.clone(),
                                tool: tool_name.to_string(),
                            },
                        );
                    }
                    Some(Err(error)) => {
                        let raw_error = error.to_string();
                        log::error!(
                            "Ошибка refmod-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            raw_error
                        );
                        // Честный текст (core §2.2): Usage/NotFound/Io несут конкретную
                        // причину — маскировать «внутренней ошибкой» нельзя (иначе агент
                        // гоняет ретраи детерминированного отказа).
                        if vram::is_resource_error(&raw_error)
                            || vram::is_honest_tool_error(&error)
                        {
                            tool_output =
                                Some(vram::tool_error_to_output(tool_name, error));
                        } else {
                            tool_output = Some(format!(
                                "Ошибка '{}': внутренняя ошибка refmod-обработки",
                                tool_name
                            ));
                        }
                    }
                    None => {
                        tool_output = Some(format!(
                            "Ошибка: Инструмент '{}' не найден.",
                            tool_name
                        ));
                    }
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
