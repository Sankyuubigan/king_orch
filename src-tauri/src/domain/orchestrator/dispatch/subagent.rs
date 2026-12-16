//! Вызов сабагента / обработка невалидного `target`
//! (`RunContext::handle_subagent_call`).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::*;
use crate::domain::parsers::*; // ParsedOrchestratorResponse

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Блок вызова сабагента / обработки невалидного `target`.
    ///
    /// Рекурсивно вызывает `run_agent_node` для найденного сабагента и
    /// сохраняет отчёт; при невалидном target инкрементирует счётчик и
    /// подмешивает корректирующее сообщение. Возвращает `DispatchCtl`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_subagent_call(
        &mut self,
        parsed: &ParsedOrchestratorResponse,
        gen_start: Instant,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
        max_gen_tokens: usize,
    ) -> Result<DispatchCtl, String> {
        // Деструктуризация на непересекающиеся поля: снимает конфликт
        // «&mut self + передача &mut messages в рекурсивный run_agent_node».
        let RunContext {
            engine,
            agent,
            agents,
            messages,
            msg_counter,
            all_sub_calls,
            llm_messages,
            final_response,
            consecutive_invalid_targets,
            thought_logged,
            log_cb,
            status_cb,
            subcall_cb,
            stream_meta,
            prompt_log,
            bins_dir,
            grammars_dir,
            model_params,
            format_type,
            cancel_flag,
            depth,
            has_tools_for_prompt,
            all_tools,
            continuation_raw,
            continuation_mark,
            session_id,
            workspace_root,
            write_root,
            request_media,
            image_artifacts,
            write_outside,
            agent_grammar: _,
            active_grammar: _,
            ..
        } = self;

        // Резолв сабагента в команде ВЫЗЫВАЮЩЕГО: `frontend/shadow_worker` и
        // `planner` — локальные ссылки. Строгая ошибка вместо `.find()`:
        // неудачный резолв уходит в ветку «невалидный target» с фидбэком модели.
        let resolved_subagent = crate::domain::agent_manager::resolve_agent(
            agents,
            (*agent).folder.as_deref(),
            &parsed.target,
        );
        if let Ok(subagent) = resolved_subagent {
            *consecutive_invalid_targets = 0;
            log_agent_thought(
                &*log_cb,
                *agent,
                "вызов",
                &parsed.target,
                &parsed.thought,
                gen_start.elapsed().as_secs_f32(),
                *depth,
            );
            *thought_logged = true;

            (*log_cb)(format!(
                "📞 {} вызывает сабагента: {}",
                (*agent).name,
                subagent.name
            ));

            let start_len = (**all_sub_calls).len();
            let mut sub_pending_signal = None;
            let sub_result = run_agent_node(
                (*log_cb).clone(),
                (*status_cb).clone(),
                (*subcall_cb).clone(),
                *engine,
                subagent,
                *agents,
                parsed.content.clone(),
                vec![],
                request_media.clone(),
                image_artifacts.clone(),
                max_gen_tokens,
                *model_params,
                *format_type,
                cancel_flag.clone(),
                *depth + 1,
                &mut **all_sub_calls,
                Some((*agent).name.clone()),
                *bins_dir,
                *grammars_dir,
                &mut **messages,
                &mut **msg_counter,
                String::new(),
                None,
                stream_meta.clone(),
                false,
                prompt_log.clone(),
                session_id.clone(),
                workspace_root.clone(),
                write_root.clone(),
                *write_outside,
                &mut sub_pending_signal,
            )?;
            let end_len = (**all_sub_calls).len();
            let node_sub_calls = if start_len < end_len {
                Some((**all_sub_calls)[start_len..end_len].to_vec())
            } else {
                None
            };

            if sub_result.starts_with(AGENT_ERROR_PREFIX) {
                (*log_cb)(format!(
                    "❌ Сабагент '{}' вернул ошибку — fold: {}",
                    subagent.id, sub_result
                ));
                let err_msg = ChatMessage {
                    id: Some(format!("msg_{}", **msg_counter)),
                    msg_type: "thought".to_string(),
                    content: sub_result.clone(),
                    sub_calls: node_sub_calls.clone(),
                    author: Some(subagent.id.clone()),
                    model: Some(extract_model_filename((*engine).model_path())),
                    time_sec: None,
                    attachments: None,
                    phase: Some(2),
                    author_name: Some(subagent.name.clone()),
                };
                push_report(&mut **messages, err_msg);
                **msg_counter += 1;
                *final_response = sub_result;
                return Ok(DispatchCtl::Break);
            }

            let msg = ChatMessage {
                id: Some(format!("msg_{}", **msg_counter)),
                msg_type: "thought".to_string(),
                content: sub_result.clone(),
                sub_calls: node_sub_calls.clone(),
                author: Some(subagent.id.clone()),
                model: Some(extract_model_filename((*engine).model_path())),
                time_sec: None,
                attachments: None,
                phase: Some(2),
                author_name: Some(subagent.name.clone()),
            };
            push_report(&mut **messages, msg);
            **msg_counter += 1;
            // Сигнал сабагента сохраняется ПОСЛЕ thought.
            if let Some(signal) = sub_pending_signal.take() {
                push_report(&mut **messages, signal);
                **msg_counter += 1;
            }

            let is_cloud = self.engine.is_cloud();
            let new_sys = build_system_prompt(
                *agent,
                &**messages,
                *has_tools_for_prompt,
                all_tools,
                max_gen_tokens,
                self.signal_contract.as_ref(),
                self.native_tools.is_some(),
                self.hybrid_gbnf.is_some(),
                is_cloud,
            );
            if let Some(f) = llm_messages.first_mut() {
                if f.role == "system" {
                    f.content = new_sys;
                }
            }
            llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.to_string()
                } else {
                    raw_response.to_string()
                },
                ..Default::default()
            });
            continuation_raw.clear();
            *continuation_mark = None;
            llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: format!(
                    "Отчет от {}:\n{}\n\nЕсли достаточно — ответь ОБЫЧНЫМ ТЕКСТОМ.",
                    subagent.name,
                    truncate_result(&sub_result, 2000)
                ),
                ..Default::default()
            });
            Ok(DispatchCtl::Continue)
        } else {
            *consecutive_invalid_targets += 1;
            if *consecutive_invalid_targets >= 3 {
                (*log_cb)(format!(
                    "❌ {} превысил лимит неверных target-вызовов (3).",
                    (*agent).name
                ));
                *final_response = format!(
                    "{} Агент '{}' вызывает несуществующего сабагента '{}'. Невозможно продолжить.",
                    AGENT_ERROR_PREFIX,
                    (*agent).id,
                    parsed.target
                );
                return Ok(DispatchCtl::Break);
            }
            llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: if is_continuation {
                    combined.to_string()
                } else {
                    raw_response.to_string()
                },
                ..Default::default()
            });
            continuation_raw.clear();
            *continuation_mark = None;
            let valid_ids = valid_agent_ids(*agents, &(*agent).id, "primary");
            let error_msg = if valid_ids.is_empty() {
                format!("Ошибка: Агент '{}' не найден.", parsed.target)
            } else {
                format!("Ошибка: Агент '{}' не найден. Доступные агенты: {}. Ответь JSON с одним из них.", parsed.target, valid_ids.join(", "))
            };
            llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: error_msg,
                ..Default::default()
            });
            Ok(DispatchCtl::Continue)
        }
    }
}
