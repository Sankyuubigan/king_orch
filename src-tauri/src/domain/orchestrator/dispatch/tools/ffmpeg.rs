//! Группа FFmpeg-инструментов (SSOT-ядро — плагин plugin-ffmpeg-wrapper):
//! probe (ffprobe) + run (монтаж). Гейт источников — внутри
//! execute_ffmpeg_tool. VRAM-suspend не нужен: ffmpeg — CPU-процесс.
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
    pub(super) fn try_handle_ffmpeg(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        if !crate::infra::is_ffmpeg_tool(tool_name) {
            return None;
        }
        let tool_output;
        let mut tool_succeeded = false;
        // 🎬 FFmpeg-тулы (SSOT-ядро — плагин plugin-ffmpeg-wrapper): probe
        // (ffprobe) + run (монтаж, результат рядом с исходником с
        // суффиксом). Гейт источников — внутри execute_ffmpeg_tool
        // (вложения юзера + артефакты сессии). VRAM-suspend не нужен:
        // ffmpeg — CPU-процесс, с движком не конфликтует.
        let granted = self
            .all_tools
            .iter()
            .any(|(meta, name, _)| meta == "ffmpeg" && name == tool_name);
        if !granted {
            tool_output = Some(format!(
                "Ошибка '{}': инструмент недоступен агенту '{}'",
                tool_name, self.agent.id
            ));
        } else {
            let media_ctx = crate::infra::ToolCtx {
                workspace_root: &self.workspace_root,
                write_root: &self.write_root,
                write_outside: self.write_outside,
                session_id: &self.session_id,
                approver: &self.approver,
                agent_id: &self.agent.id,
                bins_dir: self.bins_dir,
                image_artifacts: Some(&self.image_artifacts),
            };
            let allowed_sources = self.request_media.current_attachment_paths();
            match crate::infra::execute_ffmpeg_tool(tool_name, arguments, &media_ctx, &allowed_sources)
            {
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
                        "Ошибка ffmpeg-тула '{}' (агент '{}'): {}",
                        tool_name,
                        self.agent.id,
                        raw_error
                    );
                    // Честный текст (core §2.2): Usage/NotFound/Forbidden несут
                    // конкретную причину (включая stderr ffmpeg) — маскировать
                    // её «внутренней ошибкой» нельзя, иначе агент не исправит
                    // команду.
                    if vram::is_resource_error(&raw_error)
                        || vram::is_honest_tool_error(&error)
                    {
                        tool_output =
                            Some(vram::tool_error_to_output(tool_name, error));
                    } else {
                        tool_output = Some(format!(
                            "Ошибка '{}': внутренняя ошибка ffmpeg-обработки",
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
