//! Группа медиа-инструментов (`generate_image` / `edit_image` / `upscale_image`
//! / `generate_video`): резолв вложений, VRAM-suspend chat-движка, честные
//! тексты ошибок.
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::super::*;
use super::is_media_tool;
use crate::domain::orchestrator::vram;
use serde_json::Value;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    pub(super) fn try_handle_media(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if !is_media_tool(tool_name) {
            return None;
        }
        let mut tool_output = None;
        let mut tool_succeeded = false;
        let granted = self
            .all_tools
            .iter()
            .any(|(meta, name, _)| meta == "media" && name == tool_name);
        if !granted {
            tool_output = Some(format!(
                "Ошибка '{}': инструмент недоступен агенту '{}'",
                tool_name, self.agent.id
            ));
        }
        if tool_output.is_none() && tool_name == "generate_image" && !self.request_media.current_attachments().is_empty() {
            tool_output = Some(vram::tool_error_to_output(
                tool_name,
                crate::infra::ToolError::Usage(
                    "К текущему запросу прикреплены изображения. Используйте 'edit_image' или 'upscale_image' с указанием 'source_image_ids' вместо генерации с нуля.".to_string()
                ),
            ));
        }
        let mut selected_attachments = Vec::new();
        if tool_output.is_none() && matches!(tool_name, "edit_image" | "upscale_image") {
            let requested_ids = arguments
                .get("source_image_ids")
                .and_then(serde_json::Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(serde_json::Value::as_str)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            log::debug!(
                "[media] Resolving source_image_ids for agent '{}': ids={:?}",
                self.agent.id,
                requested_ids
            );
            match self
                .request_media
                .resolve_arguments(arguments, &*self.messages)
            {
                Ok(attachments) => {
                    log::info!(
                        "[media] Resolved source_image_ids for agent '{}': requested={} resolved={}",
                        self.agent.id,
                        requested_ids.len(),
                        attachments.len()
                    );
                    selected_attachments = attachments;
                }
                Err(error) => {
                    tool_output = Some(vram::tool_error_to_output(
                        tool_name,
                        crate::infra::ToolError::Usage(error),
                    ));
                }
            }
        }
        // generate_video: явная роль картинки (§00.2, video_image_gate_error).
        // source_image_ids опционален (t2va — видео с нуля), поэтому общий
        // resolve_arguments (там ключ обязателен) не подходит. Молча терять
        // данные юзера запрещено, но и молча делать вложение первым кадром
        // нельзя: эскиз-референс обязан уезжать в t2va (image_usage:"reference").
        if tool_output.is_none() && tool_name == "generate_video" {
            let image_usage = arguments.get("image_usage").and_then(|v| v.as_str());
            if let Some(error) = crate::infra::video_image_gate_error(
                image_usage,
                arguments.get("source_image_ids").is_some(),
                !self.request_media.current_attachments().is_empty(),
            ) {
                tool_output = Some(vram::tool_error_to_output(
                    tool_name,
                    crate::infra::ToolError::Usage(error),
                ));
            } else if arguments.get("source_image_ids").is_some() {
                match self
                    .request_media
                    .resolve_arguments(arguments, &*self.messages)
                {
                    Ok(attachments) => {
                        log::info!(
                            "[media] Resolved source_image_ids for video agent '{}': resolved={}",
                            self.agent.id,
                            attachments.len()
                        );
                        selected_attachments = attachments;
                    }
                    Err(error) => {
                        tool_output = Some(vram::tool_error_to_output(
                            tool_name,
                            crate::infra::ToolError::Usage(error),
                        ));
                    }
                }
            }
        }
        if tool_output.is_none() {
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
            let was_suspended = self.engine.suspend_for_external_compute();
            if was_suspended {
                (self.log_cb)("⏸ LLM-движок выгружен из VRAM на время генерации изображения (KV-кэш будет потерян)".to_string());
                log::info!("⏸ LLM suspend перед '{}' (агент '{}')", tool_name, self.agent.id);
            }
            // media-тулы (image → video фолбэк): None = не media, дальше generic path.
            // VRAM-suspend общий: spawn движка генерации выгружает chat-движок.
            let image_result =
                crate::infra::execute_image_tool(
                    tool_name,
                    arguments,
                    &code_ctx,
                    &selected_attachments,
                )
                .or_else(|| {
                    crate::infra::execute_video_tool(
                        tool_name,
                        arguments,
                        &code_ctx,
                        &selected_attachments,
                    )
                });
            if was_suspended {
                match self.engine.resume_after_external_compute() {
                    Ok(()) => {
                        (self.log_cb)("▶ LLM-движок перезапущен после генерации изображения".to_string());
                        log::info!("▶ LLM resume после '{}' (агент '{}')", tool_name, self.agent.id);
                    }
                    Err(error) => {
                        (self.log_cb)(format!("⚠️ Не удалось перезапустить LLM после генерации: {}", error));
                        log::error!("LLM resume после '{}' не удался: {}", tool_name, error);
                    }
                }
            }
            match image_result {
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
                        "Ошибка media-тула '{}' (агент '{}'): {}",
                        tool_name,
                        self.agent.id,
                        raw_error
                    );
                    // Честный текст (core §2.2): у NotFound/Usage/Forbidden есть
                    // конкретная причина в Display («Не найдено: Активный бандл …
                    // скачан не полностью … Скачайте его в Настройки …») — маскировать
                    // её «внутренней ошибкой» = ложь, из-за которой агент гонял
                    // ретраи детерминированного отказа. Обезличенный текст остаётся
                    // только для Io/Timeout (их причина всегда в логе).
                    if vram::is_resource_error(&raw_error)
                        || vram::is_honest_tool_error(&error)
                    {
                        tool_output =
                            Some(vram::tool_error_to_output(tool_name, error));
                    } else {
                        tool_output = Some(format!(
                            "Ошибка '{}': внутренняя ошибка media-движка",
                            tool_name
                        ));
                    }
                }
                None => {
                    tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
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
