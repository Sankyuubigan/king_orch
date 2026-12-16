//! Группа 3D-инструментов: `mesh_concept_prompt` (read-only сборка промпта
//! концепта) и `generate_mesh` (движок trellis.cpp, паттерн media).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась,
//! порядок веток сохранён: `mesh_concept_prompt` проверяется ДО `is_mesh_tool`.

use super::super::*;
use super::is_mesh_tool;
use crate::domain::orchestrator::vram;
use serde_json::Value;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    pub(super) fn try_handle_mesh(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if tool_name == "mesh_concept_prompt" {
            let tool_output;
            let tool_succeeded = false;
            // 🧊 Text→3D сборка промпта концепта: read-only строковая функция
            // (SSOT шаблонов — core плагина). Без резолва вложений (их нет) и
            // БЕЗ VRAM-suspend — GPU не трогает; ошибки Usage идут в общую
            // механику ретраев с фидбэком.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "mesh" && name == tool_name);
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
                tool_output = Some(
                    match crate::infra::execute_mesh_tool(tool_name, arguments, &code_ctx, &[]) {
                        Some(Ok(output)) => output,
                        Some(Err(error)) => {
                            vram::tool_error_to_output(tool_name, error)
                        }
                        None => format!("Ошибка '{}': не найден.", tool_name),
                    },
                );
            }
            return Some((
                tool_output
                    .unwrap_or_else(|| format!("Ошибка: Инструмент '{}' не найден.", tool_name)),
                true,
                tool_succeeded,
            ));
        }
        if !is_mesh_tool(tool_name) {
            return None;
        }
        let mut tool_output = None;
        let mut tool_succeeded = false;
        // 🧊 3D-тул (§1 AGENTS.md, паттерн media): источник — РОВНО одно
        // изображение. Резолв source_image_ids: каталог изображений
        // (req_NN/hist_NN/легаси-hex); фолбэк — реестр артефактов сессии
        // (id "artifact_N" от edit_image этого же хода: кросс-тул ЧТЕНИЕ
        // источника легально, attach остаётся строгим — resolve по тулу).
        let granted = self
            .all_tools
            .iter()
            .any(|(meta, name, _)| meta == "mesh" && name == tool_name);
        if !granted {
            tool_output = Some(format!(
                "Ошибка '{}': инструмент недоступен агенту '{}'",
                tool_name, self.agent.id
            ));
        }
        let mut selected_attachments = Vec::new();
        if tool_output.is_none() {
            let source_ids = arguments
                .get("source_image_ids")
                .and_then(serde_json::Value::as_array)
                .map(|ids| {
                    ids.iter()
                        .filter_map(serde_json::Value::as_str)
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if source_ids.is_empty() {
                tool_output = Some(vram::tool_error_to_output(
                    tool_name,
                    crate::infra::ToolError::Usage(
                        "source_image_ids обязателен: выбери один ID из списка доступных изображений"
                            .to_string(),
                    ),
                ));
            } else {
                match self.request_media.resolve(&source_ids, &*self.messages) {
                    Ok(attachments) => selected_attachments = attachments,
                    Err(catalog_error) => {
                        let mut fallback = Vec::with_capacity(source_ids.len());
                        let mut failed: Option<String> = None;
                        for id in &source_ids {
                            match self.image_artifacts.resolve_any(id) {
                                Ok(path) => {
                                    match crate::infra::tools::media::image_path_to_attachment(&path) {
                                        Ok(attachment) => fallback.push(attachment),
                                        Err(error) => {
                                            failed = Some(error);
                                            break;
                                        }
                                    }
                                }
                                Err(registry_error) => {
                                    failed = Some(format!(
                                        "ID '{}' не разрешён: каталог изображений — {}; артефакты сессии — {}",
                                        id, catalog_error, registry_error
                                    ));
                                    break;
                                }
                            }
                        }
                        match failed {
                            Some(error) => tool_output = Some(vram::tool_error_to_output(
                                tool_name,
                                crate::infra::ToolError::Usage(error),
                            )),
                            None => selected_attachments = fallback,
                        }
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
                (self.log_cb)("⏸ LLM-движок выгружен из VRAM на время 3D-генерации (KV-кэш будет потерян)".to_string());
                log::info!("⏸ LLM suspend перед '{}' (агент '{}')", tool_name, self.agent.id);
            }
            let mesh_result =
                crate::infra::execute_mesh_tool(tool_name, arguments, &code_ctx, &selected_attachments);
            if was_suspended {
                match self.engine.resume_after_external_compute() {
                    Ok(()) => {
                        (self.log_cb)("▶ LLM-движок перезапущен после 3D-генерации".to_string());
                        log::info!("▶ LLM resume после '{}' (агент '{}')", tool_name, self.agent.id);
                    }
                    Err(error) => {
                        (self.log_cb)(format!("⚠️ Не удалось перезапустить LLM после 3D-генерации: {}", error));
                        log::error!("LLM resume после '{}' не удался: {}", tool_name, error);
                    }
                }
            }
            match mesh_result {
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
                        "Ошибка mesh-тула '{}' (агент '{}'): {}",
                        tool_name,
                        self.agent.id,
                        raw_error
                    );
                    // Честный текст (core §2.2): у NotFound/Usage причина в
                    // Display (префлайт с инструкцией установки, валидация
                    // аргументов) — маскировать «внутренней ошибкой» = ложь.
                    if vram::is_resource_error(&raw_error)
                        || vram::is_honest_tool_error(&error)
                    {
                        tool_output = Some(vram::tool_error_to_output(tool_name, error));
                    } else {
                        tool_output = Some(format!(
                            "Ошибка '{}': внутренняя ошибка 3D-движка",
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
