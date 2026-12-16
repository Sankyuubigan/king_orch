//! Сетевая группа инструментов: web (веб-поиск), browser (CDP), fetch (чтение
//! страниц), assist (вспомогательные), research (исследовательские), youtube
//! (субтитры). Все — нативные замены MCP-серверов, VRAM-suspend не нужен.
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась,
//! порядок веток сохранён: web → browser → fetch → assist → research → youtube.

use super::super::*;
use serde_json::Value;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    pub(super) fn try_handle_net(
        &mut self,
        tool_name: &str,
        arguments: &Value,
    ) -> Option<(String, bool, bool)> {
        let tool_output;
        let mut tool_succeeded = false;
        if crate::infra::is_web_tool(tool_name) {
            // 🌐 Веб-поиск (SSOT-ядро — крейт web-tools): нативная замена MCP
            // web_search.ts, контракт модели прежний (имя/schema/формат вывода).
            // Кеш и статистика движков — в bins_dir (преемственность с TS).
            // VRAM-suspend не нужен: HTTP-запросы, с движком не конфликтуют.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "web" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let web_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_web_tool(tool_name, arguments, &web_ctx) {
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
                        log::error!(
                            "Ошибка web-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        // Честный текст (core §2.2): обе ошибки web-tools
                        // (Usage из Input, Io из Network) несут конкретную
                        // причину для модели — отдаём текст как есть.
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_browser_tool(tool_name) {
            // 🌐 Браузер (SSOT-ядро — крейт browser-tools): нативная замена MCP
            // browser.ts, контракт модели прежний. Chrome — процесс, управление CDP.
            // Desktop-only: на Android is_browser_tool всегда false.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "browser" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let browser_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_browser_tool(tool_name, arguments, &browser_ctx) {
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
                        log::error!(
                            "Ошибка browser-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_fetch_tool(tool_name) {
            // 🌐 Чтение веб-страниц (SSOT-ядро — крейт fetch-tools): нативная
            // замена MCP docs_fetcher.ts, контракт модели прежний. SSRF-гард
            // проверяет каждый хоп редиректа. Только сеть — VRAM-suspend не нужен.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "fetch" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let fetch_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_fetch_tool(tool_name, arguments, &fetch_ctx) {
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
                        log::error!(
                            "Ошибка fetch-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_assist_tool(tool_name) {
            // 🧰 Вспомогательные тулы (GetCurrentTime, ReadSection): нативная
            // замена MCP-серверов time.ts / markdown_section_reader.ts.
            // Только локальные вычисления и чтение файла — VRAM-suspend не нужен.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "assist" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let assist_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_assist_tool(tool_name, arguments, &assist_ctx) {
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
                        log::error!(
                            "Ошибка assist-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_research_tool(tool_name) {
            // 🔎 Исследовательские тулы (SSOT-ядро — крейт research-tools):
            // нативная замена MCP-серверов github_search/academic_search/
            // youtube_search/knowledge_api, контракт модели прежний
            // (имя/schema/формат вывода). Только сеть — VRAM-suspend не нужен.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "research" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let research_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_research_tool(tool_name, arguments, &research_ctx) {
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
                        log::error!(
                            "Ошибка research-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        // Честный текст: Usage (Input) и Io (Network) несут
                        // конкретную причину для модели — отдаём как есть.
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else if crate::infra::is_youtube_tool(tool_name) {
            // 📺 Субтитры YouTube (SSOT-механика — плагин plugin-ytdlp-wrapper,
            // engine::subtitles): нативная замена MCP youtube_mcp.ts, контракт
            // модели прежний (имя/schema/формат вывода). Каталог движка и cookies
            // резолвит адаптер из конфига плагина; VRAM-suspend не нужен: HTTP +
            // yt-dlp во временный каталог, с движком LLM не конфликтуют.
            let granted = self
                .all_tools
                .iter()
                .any(|(meta, name, _)| meta == "youtube" && name == tool_name);
            if !granted {
                tool_output = Some(format!(
                    "Ошибка '{}': инструмент недоступен агенту '{}'",
                    tool_name, self.agent.id
                ));
            } else {
                let yt_ctx = crate::infra::ToolCtx {
                    workspace_root: &self.workspace_root,
                    write_root: &self.write_root,
                    write_outside: self.write_outside,
                    session_id: &self.session_id,
                    approver: &self.approver,
                    agent_id: &self.agent.id,
                    bins_dir: self.bins_dir,
                    image_artifacts: None,
                };
                match crate::infra::execute_youtube_tool(tool_name, arguments, &yt_ctx) {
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
                        log::error!(
                            "Ошибка youtube-тула '{}' (агент '{}'): {}",
                            tool_name,
                            self.agent.id,
                            error
                        );
                        // Честный текст (core §2.2): Usage/NotFound несут конкретную
                        // причину для модели (нет prepare, нет субтитров, yt-dlp не
                        // установлен) — отдаём текст как есть.
                        tool_output = Some(error.to_string());
                    }
                    None => {
                        tool_output = Some(format!("Ошибка: Инструмент '{}' не найден.", tool_name));
                    }
                }
            }
        } else {
            return None;
        }
        Some((
            tool_output.unwrap_or_else(|| format!("Ошибка: Инструмент '{}' не найден.", tool_name)),
            true,
            tool_succeeded,
        ))
    }
}
