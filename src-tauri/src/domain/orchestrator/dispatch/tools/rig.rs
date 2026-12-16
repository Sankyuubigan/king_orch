//! Группа риг-инструментов (`rig_mesh`, этап 2 PRP «Риггинг skin-tokens.md»):
//! источник — РОВНО один GLB, CPU-процесс (VRAM-suspend не нужен).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::super::*;
use super::{is_rig_tool, normalized_mesh_path};
use crate::domain::orchestrator::vram;
use serde_json::Value;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    pub(super) fn try_handle_rig(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if !is_rig_tool(tool_name) {
            return None;
        }
        let mut tool_output = None;
        let mut tool_succeeded = false;
        // 🧩 Риггинг (этап 2, PRP «Риггинг skin-tokens.md»): источник —
        // РОВНО один GLB. Резолв source_mesh_ids: реестр артефактов
        // сессии (id "artifact_N" от generate_mesh/rig_mesh — кросс-тул
        // ЧТЕНИЕ источника легально, attach остаётся строгим — resolve по
        // тулу); фолбэк — allow-read вложение юзера (точный путь из
        // каталога {{ mesh_files }}, гейт §00.2: сравнение с
        // current_attachment_paths, произвольные пути диска недоступны).
        // VRAM-suspend не нужен: skintokens-cli — CPU-процесс.
        let granted = self
            .all_tools
            .iter()
            .any(|(meta, name, _)| meta == "rig" && name == tool_name);
        if !granted {
            tool_output = Some(format!(
                "Ошибка '{}': инструмент недоступен агенту '{}'",
                tool_name, self.agent.id
            ));
        }
        let mut selected_attachments = Vec::new();
        if tool_output.is_none() {
            let source_ids = arguments
                .get("source_mesh_ids")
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
                        "source_mesh_ids обязателен: выбери один GLB — artifact_N из \
                         результата generate_mesh/rig_mesh или путь файла из каталога \
                         [GLB ЧАТА]"
                            .to_string(),
                    ),
                ));
            } else {
                let allowed_sources = self.request_media.current_attachment_paths();
                let mut failed: Option<String> = None;
                for id in &source_ids {
                    let resolved = if let Ok(path) = self.image_artifacts.resolve_any(id) {
                        Some(crate::infra::tools::rig::rigged_path_to_attachment(&path))
                    } else if let Some(allowed) = allowed_sources
                        .iter()
                        .find(|a| normalized_mesh_path(a) == normalized_mesh_path(id))
                    {
                        Some(crate::infra::tools::rig::rigged_path_to_attachment(allowed))
                    } else {
                        failed = Some(format!(
                            "ID '{}' не разрешён: источник — artifact_N из результатов \
                             generate_mesh/rig_mesh этой сессии ИЛИ точный путь файла из \
                             каталога [GLB ЧАТА]",
                            id
                        ));
                        None
                    };
                    match resolved {
                        None => break,
                        Some(Ok(att)) => selected_attachments.push(att),
                        Some(Err(error)) => {
                            failed = Some(error);
                            break;
                        }
                    }
                }
                if let Some(error) = failed {
                    tool_output = Some(vram::tool_error_to_output(
                        tool_name,
                        crate::infra::ToolError::Usage(error),
                    ));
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
            let rig_result = crate::infra::execute_rig_tool(
                tool_name,
                arguments,
                &code_ctx,
                &selected_attachments,
            );
            match rig_result {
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
                        "Ошибка rig-тула '{}' (агент '{}'): {}",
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
                            "Ошибка '{}': внутренняя ошибка риггинга",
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
