//! Исполнение tool-вызовов цикла агента: legacy-конверт (`execute_tool_call`)
//! и нативные OpenAI `tools[]` (`execute_native_tool_calls`).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::tools::{is_media_tool, is_mesh_tool, is_rig_tool};
use super::*;
use crate::domain::orchestrator::vram;
use serde_json::Value;
use std::time::Instant;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Блок диспетчеризации инструментов: разбор `parse_tool_call` результата
    /// LLM, исполнение built-in / MCP-инструментов, обработка ошибок.
    ///
    /// Возвращает `DispatchCtl` (Continue = «продолжить цикл», Break = «вернуть
    /// final_response»). `Err` пробрасывается `?` — означает `return Err(..)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_tool_call(
        &mut self,
        tool_name: &str,
        arguments: &Value,
        thought: &str,
        gen_start: Instant,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
        parse_target: &str,
        response: &str,
    ) -> Result<DispatchCtl, String> {
        self.action_found = true;
        self.consecutive_incomplete = 0;
        log_agent_thought(
            &self.log_cb,
            self.agent,
            "инструмент",
            tool_name,
            thought,
            gen_start.elapsed().as_secs_f32(),
            self.depth,
        );
        self.thought_logged = true;

        (self.status_cb)(format!("Выполнение {}...", tool_name), 60);
        let args_str = arguments.to_string();
        // Наблюдаемость формы конверта (Баг B, 21.11.2026): когда тул получает
        // пустые/чужие аргументы, ключи arriving-объекта сразу видны в логе —
        // без реконструкции по сырым выводам модели.
        let args_keys = arguments
            .as_object()
            .map(|o| {
                o.keys()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_else(|| "<не объект>".to_string());
        (self.log_cb)(format!(
            "🔧 Агент '{}' вызвал инструмент {}: keys=[{}] {}",
            self.agent.name,
            tool_name,
            args_keys,
            safe_truncate(&args_str, 200)
        ));
        // emit_signal — особый сигнальный инструмент (legacy-конверт): требует полного
        // цикла сигнала (валидация контракта, сохранение в сессию). Нативным агентам
        // (coder/research) не выдаётся — их инструменты фильтруются в mod.rs.
        if tool_name == "emit_signal" {
            return self.handle_emit_signal(
                arguments,
                thought,
                gen_start,
                raw_response,
                combined,
                parse_target,
                response,
                false,
                is_continuation,
            );
        }

        let (output, tool_found, tool_succeeded) = self.run_tool_core(tool_name, arguments);

        if !tool_found {
            // Проверка «модель спутала tool и target»: ссылка обязана резолвиться
            // как агент В КОМАНДЕ ВЫЗЫВАЮЩЕГО (legacy-режим адресует субагентов
            // локально: `frontend/shadow_worker` или `planner`). Молчаливого
            // сравнения по `id` больше нет — оно не отличило бы чужую команду.
            if crate::domain::agent_manager::resolve_agent(
                self.agents,
                self.agent.folder.as_deref(),
                tool_name,
            )
            .is_ok_and(|a| a.id != self.agent.id)
            {
                (self.log_cb)(format!("🔄 Синтаксическая ошибка: '{}' использовал 'tool' для вызова сабагента '{}' вместо 'target'.", self.agent.name, tool_name));
                if self.consecutive_failed_tools >= 3 {
                    self.final_response = format!("{} Синтаксическая ошибка (3 попытки): агент '{}' продолжает использовать 'tool' вместо 'target'. Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                    return Ok(DispatchCtl::Break);
                }
                self.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: if is_continuation {
                        combined.to_string()
                    } else {
                        raw_response.to_string()
                    },
                    ..Default::default()
                });
                self.continuation_raw.clear();
                self.continuation_mark = None;
                self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!("⚠️ ОШИБКА_СИНТАКСИСА: ты использовал 'tool' для вызова сабагента '{}'. Это сабагент, а не инструмент. Исправь: используй 'target'. Пример: {{\"thought\": \"...\", \"target\": \"{}\", \"task_or_response\": \"...\"}}.", tool_name, tool_name) , ..Default::default()});
                return Ok(DispatchCtl::Continue);
            }
        }

        if self.depth == 0 && tool_found && tool_name != "emit_signal" {
            let stored = safe_truncate(&output, THOUGHT_STORE_MAX_CHARS);
            self.messages.push(ChatMessage {
                id: Some(format!("msg_{}", self.msg_counter)),
                msg_type: "thought".to_string(),
                content: format!(
                    "🔧 Вызван инструмент {}: {}\nРезультат: {}",
                    tool_name,
                    safe_truncate(&args_str, 200),
                    stored
                ),
                sub_calls: None,
                author: Some(self.agent.id.clone()),
                model: Some(extract_model_filename(self.engine.model_path())),
                time_sec: None,
                attachments: None,
                phase: None,
                author_name: Some(self.agent.name.clone()),
            });
            *self.msg_counter += 1;
        }

        if !tool_found || !tool_succeeded {
            // Ресурсная ошибка image-движка (нет памяти) — не «плохие аргументы»:
            // повтор тем же способом бесполезен. Честный стоп сразу (§2.2, §1.7.1).
            if vram::is_resource_error(&output)
                && (is_media_tool(tool_name) || is_mesh_tool(tool_name) || is_rig_tool(tool_name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: tool_name.to_string(),
                    arguments: args_str,
                    result: output.clone(),
                });
                log::error!("Ресурсная ошибка image-тула '{}' (агент '{}'): {}", tool_name, self.agent.id, output);
                self.final_response = vram::resource_error_fatal(&self.agent.id, tool_name, &output);
                return Ok(DispatchCtl::Break);
            }
            // Детерминированная сетап-ошибка media-тула (бандл не скачан /
            // движок не установлен / бандла нет в каталоге): ни один ретрай не
            // меняет состояние диска, приказ «вызови СНОВА» порождал три
            // бессмысленных прогона и ложный финал про «лимит». Честный стоп сразу.
            if vram::is_setup_error(&output)
                && (is_media_tool(tool_name) || is_mesh_tool(tool_name) || is_rig_tool(tool_name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: tool_name.to_string(),
                    arguments: args_str,
                    result: output.clone(),
                });
                log::error!("Сетап-ошибка media-тула '{}' (агент '{}'): {}", tool_name, self.agent.id, output);
                self.final_response = vram::setup_error_fatal(&output);
                return Ok(DispatchCtl::Break);
            }
            self.consecutive_failed_tools += 1;
            if self.consecutive_failed_tools >= 3 {
                self.final_response = format!("{} Лимит неудачных вызовов инструмента ({}). Агент: '{}'. Инструмент: '{}'. Невозможно продолжить.", AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id, tool_name);
                return Ok(DispatchCtl::Break);
            }
            self.tool_calls.push(ToolCallInfo {
                tool_name: tool_name.to_string(),
                arguments: args_str,
                result: output.clone(),
            });
            self.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.to_string()
                } else {
                    raw_response.to_string()
                },
                ..Default::default()
            });
            self.continuation_raw.clear();
            self.continuation_mark = None;
            self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!("[РЕЗУЛЬТАТ ИНСТРУМЕНТА {}]:\n{}\n\n⚠️ Инструмент вернул ошибку. Проверь аргументы и вызови инструмент СНОВА с исправленными данными.", tool_name, output) , ..Default::default()});
            return Ok(DispatchCtl::Continue);
        }
        self.consecutive_failed_tools = 0;
        // Состояние «инструмент был успешно вызван» (prompt-канал) — GUARD
        // «финал без тулов» смотрит на него так же, как native-ветка на native_used.
        self.prompt_tool_used = true;
        self.tool_calls.push(ToolCallInfo {
            tool_name: tool_name.to_string(),
            arguments: args_str,
            result: output.clone(),
        });
        // Большие результаты — в spill-файл, модели отдаём выжимку (лечит
        // раздувание контекста). Счётчик spill_idx уникален в рамках вызова.
        let (model_output, _spilled) = spill_if_large(&output, &self.agent.id, self.spill_idx);
        self.spill_idx += 1;
        self.llm_messages.push(LlmMessage {
            role: "assistant".to_string(),
            content: if is_continuation {
                combined.to_string()
            } else {
                raw_response.to_string()
            },
            ..Default::default()
        });
        self.continuation_raw.clear();
        self.continuation_mark = None;
        self.llm_messages.push(LlmMessage { role: "user".to_string(), content: format!("[РЕЗУЛЬТАТ ИНСТРУМЕНТА {}]:\n{}\n\nЕсли задача выполнена — ответь ОБЫЧНЫМ ТЕКСТОМ.", tool_name, model_output) , ..Default::default()});
        Ok(DispatchCtl::Continue)
    }

    /// Нативный OpenAI tools[]: исполняет ВСЕ tool_calls из одного ответа модели
    /// (finish_reason="tool_calls"). История ведётся в правильном OpenAI-формате:
    /// assistant-сообщение с полем `tool_calls` + отдельные сообщения роли "tool"
    /// с tool_call_id на каждый результат. Первый успешный вызов поднимает
    /// native_used (GUARD «финал без единого тула» его отслеживает).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute_native_tool_calls(
        &mut self,
        calls: &[ToolCall],
        _gen_start: Instant,
        assistant_text: &str,
    ) -> Result<DispatchCtl, String> {
        if calls.is_empty() {
            return Ok(DispatchCtl::Continue);
        }
        self.action_found = true;
        self.consecutive_incomplete = 0;
        self.thought_logged = true;

        let tool_calls_json: Vec<Value> = calls
            .iter()
            .map(|c| {
                serde_json::json!({
                    "id": c.id,
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments }
                })
            })
            .collect();

        let mut results: Vec<(String, String)> = Vec::new();
        let mut any_success = false;
        for call in calls {
            (self.status_cb)(format!("Выполнение {}...", call.name), 60);
            let args_str = call.arguments.clone();
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
            (self.log_cb)(format!(
                "🔧 Агент '{}' вызвал инструмент {}: {}",
                self.agent.name,
                call.name,
                safe_truncate(&args_str, 200)
            ));
            if crate::domain::agent_manager::resolve_agent(
                self.agents,
                self.agent.folder.as_deref(),
                &call.name,
            )
            .is_ok_and(|a| a.id != self.agent.id)
            {
                (self.log_cb)(format!("⚠️ Нативный вызов: '{}' использовал tool '{}' для сабагента — это ошибка синтаксиса (нужен target).", self.agent.name, call.name));
            }
            let (output, found, succeeded) = self.run_tool_core(&call.name, &args);
            if found && succeeded {
                any_success = true;
            }
            // Ресурсная ошибка image-движка в native-пути — честный стоп сразу,
            // как в legacy-пути (ретраи бесполезны, §2.2).
            if found
                && vram::is_resource_error(&output)
                && (is_media_tool(&call.name) || is_mesh_tool(&call.name) || is_rig_tool(&call.name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: call.name.clone(),
                    arguments: args_str.clone(),
                    result: output.clone(),
                });
                log::error!("Ресурсная ошибка image-тула '{}' (агент '{}'): {}", call.name, self.agent.id, output);
                self.final_response =
                    vram::resource_error_fatal(&self.agent.id, &call.name, &output);
                return Ok(DispatchCtl::Break);
            }
            // Детерминированная сетап-ошибка (бандл не скачан / движка нет) —
            // тот же немедленный стоп, что и в legacy-пути.
            if found
                && vram::is_setup_error(&output)
                && (is_media_tool(&call.name) || is_mesh_tool(&call.name) || is_rig_tool(&call.name))
            {
                self.tool_calls.push(ToolCallInfo {
                    tool_name: call.name.clone(),
                    arguments: args_str.clone(),
                    result: output.clone(),
                });
                log::error!("Сетап-ошибка media-тула '{}' (агент '{}'): {}", call.name, self.agent.id, output);
                self.final_response = vram::setup_error_fatal(&output);
                return Ok(DispatchCtl::Break);
            }
            self.tool_calls.push(ToolCallInfo {
                tool_name: call.name.clone(),
                arguments: args_str.clone(),
                result: output.clone(),
            });
            // Большие результаты — в spill-файл, модели отдаём конденсированное содержание.
            let (model_output, _spilled) = spill_if_large(&output, &self.agent.id, self.spill_idx);
            self.spill_idx += 1;
            results.push((call.id.clone(), model_output));

            if self.depth == 0 {
                let stored = safe_truncate(&output, THOUGHT_STORE_MAX_CHARS);
                self.messages.push(ChatMessage {
                    id: Some(format!("msg_{}", self.msg_counter)),
                    msg_type: "thought".to_string(),
                    content: format!(
                        "🔧 Вызван инструмент {}: {}\nРезультат: {}",
                        call.name,
                        safe_truncate(&args_str, 200),
                        stored
                    ),
                    sub_calls: None,
                    author: Some(self.agent.id.clone()),
                    model: Some(extract_model_filename(self.engine.model_path())),
                    time_sec: None,
                    attachments: None,
                    phase: None,
                    author_name: Some(self.agent.name.clone()),
                });
                *self.msg_counter += 1;
            }
        }

        self.consecutive_failed_tools = if any_success {
            0
        } else {
            self.consecutive_failed_tools + 1
        };
        if self.consecutive_failed_tools >= 3 {
            self.final_response = format!(
                "{} Лимит неудачных вызовов инструмента ({}). Агент: '{}'. Невозможно продолжить.",
                AGENT_ERROR_PREFIX, self.consecutive_failed_tools, self.agent.id
            );
            return Ok(DispatchCtl::Break);
        }
        if any_success {
            self.native_used = true;
        }

        // OpenAI-формат: assistant-сообщение с tool_calls + результаты роли "tool".
        // Текст боком с вызовом сохраняем в content (пустой → null в сериализации).
        let assistant_msg = LlmMessage {
            role: "assistant".to_string(),
            content: assistant_text.to_string(),
            ..Default::default()
        }
        .with_tool_calls(tool_calls_json);
        self.llm_messages.push(assistant_msg);
        for (id, content) in results {
            self.llm_messages
                .push(LlmMessage::default().as_tool_result(id, content));
        }
        self.continuation_raw.clear();
        self.continuation_mark = None;
        Ok(DispatchCtl::Continue)
    }
}
