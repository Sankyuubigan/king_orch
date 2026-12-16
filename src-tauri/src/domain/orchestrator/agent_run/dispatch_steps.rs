//! Шаги цикла агента, ведущие в dispatch: разбор tool-call, слотовый сигнал,
//! легаси-маршрутизация и финализация текстового ответа.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Разбор tool-call: валидный вызов → `execute_tool_call`; распознанный
    /// конверт с нечитаемыми arguments → фидбэк модели (тул не зовётся).
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_tool_call_parse(
        &mut self,
        parse_target: &str,
        raw_response: &str,
        combined: &str,
        response: &str,
        is_continuation: bool,
        gen_start: Instant,
    ) -> Result<Option<DispatchCtl>, String> {
        match parse_tool_call_detailed(parse_target) {
            ToolCallParse::Call {
                tool: tool_name,
                arguments,
                thought,
            } => Ok(Some(self.execute_tool_call(
                &tool_name,
                &arguments,
                &thought,
                gen_start,
                raw_response,
                combined,
                is_continuation,
                parse_target,
                response,
            )?)),
            ToolCallParse::ArgsLost {
                tool: lost_tool,
                thought: lost_thought,
                diagnostic,
            } => {
                // Правдивое состояние вместо тихой диспетчеризации Value::Null:
                // раньше тул получал null и отвечал «ops обязателен», хотя модель
                // arguments ПИСАЛА — она чинила не то и цикл вечно повторялся
                // (прогон 04.11.2026 01:33–01:40). Теперь: тул не зовётся, модель
                // получает причину (обрыв / невалидный JSON с позицией).
                log_agent_thought(
                    &self.log_cb,
                    self.agent,
                    "битые arguments",
                    &lost_tool,
                    &lost_thought,
                    gen_start.elapsed().as_secs_f32(),
                    self.depth,
                );
                // N0 — наблюдаемость: сырой конверт в лог, причина не пост-хок.
                let raw_chars: Vec<char> = parse_target.chars().collect();
                let head: String = raw_chars.iter().take(400).collect();
                let tail: String = raw_chars.iter().rev().take(400).collect();
                (self.log_cb)(format!(
                    "🧩 [{}] tool-call '{}' распознан, но arguments не читаются: {}. Сырой конверт ({}): {} …|… {}",
                    self.agent.id,
                    lost_tool,
                    diagnostic,
                    raw_chars.len(),
                    head,
                    tail
                ));
                self.action_found = true;
                self.consecutive_incomplete += 1;
                if self.consecutive_incomplete >= 3 {
                    self.final_response = format!(
                        "{} Агент '{}' трижды прислал tool-call '{}' с нечитаемыми arguments ({}). Невозможно продолжить.",
                        AGENT_ERROR_PREFIX, self.agent.id, lost_tool, diagnostic
                    );
                    return Ok(Some(DispatchCtl::Break));
                }
                self.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: raw_response.to_string(),
                    ..Default::default()
                });
                self.continuation_raw.clear();
                self.continuation_mark = None;
                self.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "⚠️ Твой tool-call распознан (инструмент `{}`), но его поле `arguments` прочитать не удалось: {}. \
Перепиши `arguments` строго валидным JSON: без комментариев (//), без строк-заглушек («пример расчета», «и так далее»), без пересказа плана. \
Большие данные дроби на НЕСКОЛЬКО вызовов инструмента — порции поменьше, каждый следующий вызов продолжает предыдущий.",
                        lost_tool, diagnostic
                    ),
                    ..Default::default()
                });
                Ok(Some(DispatchCtl::Continue))
            }
            ToolCallParse::None => Ok(None),
        }
    }

    /// Слотовые вердикты (Вариант B): сигнал собирается из слотов контракта;
    /// при провале сборки — P0-диагностика и фидбэк сломанного конверта.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_slot_signal(
        &mut self,
        parse_target: &str,
        raw_response: &str,
        combined: &str,
        response: &str,
        is_continuation: bool,
        gen_start: Instant,
    ) -> Result<Option<DispatchCtl>, String> {
        let slot_value = self
            .signal_contract
            .as_ref()
            .and_then(|c| assemble_slot_signal_value(&c.value_schema, parse_target));
        if let Some(value) = slot_value {
            // ── Вариант B (слотовые вердикты): конверта с булями нет ──
            // Каждый слот e-контракта закончился собственным вердиктом
            // `"e<k>": true|false`, обусловленным дум-телом своего элемента.
            // Значение собрано из слотов (SSOT, assemble_slot_signal_value) и
            // проходит штатную валидацию/сохранение через handle_emit_signal.
            // Если вердиктов не хватает (грамматика не применялась — облако),
            // ветка не срабатывает и ответ идёт дальше по обычным путям.
            let contract_key = self
                .signal_contract
                .as_ref()
                .expect("проверено веткой выше")
                .key
                .clone();
            let mut slot_args = serde_json::Map::new();
            slot_args.insert("key".to_string(), serde_json::Value::String(contract_key));
            slot_args.insert("value".to_string(), value);
            let slot_arguments = serde_json::Value::Object(slot_args);
            (self.log_cb)(format!(
                "🧩 [{}] сигнал собран из слотовых вердиктов (Вариант B, конверт без булей)",
                self.agent.name
            ));
            return Ok(Some(self.handle_emit_signal(
                &slot_arguments,
                "",
                gen_start,
                raw_response,
                combined,
                parse_target,
                response,
                false,
                is_continuation,
            )?));
        }
        // P0-диагностика (09.11.2026): провал слотовой сборки сигнала — не тихий.
        // Раньше guard ретраил вслепую, а какие слоты модель не написала, нигде
        // не сохранялось (полные тексты попыток терялись, причину не назвать).
        if let Some(contract) = self.signal_contract.as_ref() {
            let diag = assemble_slot_signal_value_diag(&contract.value_schema, parse_target);
            if !diag.missing.is_empty() {
                (self.log_cb)(format!(
                    "🧩 [{}] слоты сигнала '{}' не собраны из ответа: {}",
                    self.agent.name,
                    contract.key,
                    diag.missing.join("; ")
                ));
            }
        }
        if self.has_tools_for_prompt {
            (self.log_cb)(format!("⚠️ parse_tool_call: не удалось распознать tool call в ответе агента '{}' (первые 200 симв.): {}", self.agent.name, safe_truncate(parse_target, 200)));
            // Feedback-loop: модель явно пыталась вызвать инструмент (виден
            // конверт name/tool + arguments), но JSON сломан (неэкранированные
            // кавычки в content и т.п.). Возвращаем конкретную ошибку модели
            // вместо «параметр path обязателен» — она перепишет конверт в том же
            // ходе (паттерн «ошибка как tool-результат», deepseek-harness). Валидные
            // конверты сюда не попадают (их подхватил parse_tool_call выше).
            if looks_like_broken_tool_call(parse_target) {
                self.consecutive_failed_tools += 1;
                if self.consecutive_failed_tools >= 3 {
                    self.final_response = format!("{} Агент '{}' трижды выдал сломанный JSON-конверт инструмента. Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                    return Ok(Some(DispatchCtl::Break));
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
                self.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: "⚠️ Твой JSON-конверт инструмента сломан: аргументы не распарсились (скорее всего неэкранированные кавычки или переносы строк внутри \"content\"). Перепиши вызов заново: ВАЖНО, чтобы аргументы были ВАЛИДНЫМ JSON — экранируй кавычки как \\\", а переносы строк как \\n.".to_string(),
                    ..Default::default()
                });
                return Ok(Some(DispatchCtl::Continue));
            }
        }
        Ok(None)
    }

    /// Легаси-маршрутизация (`{target: ...}`) — только для агентов БЕЗ
    /// сигнального контракта: reply/user финализируется, остальное уходит
    /// в `handle_subagent_call`.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_legacy_routing(
        &mut self,
        parse_target: &str,
        raw_response: &str,
        combined: &str,
        response: &str,
        is_continuation: bool,
        gen_start: Instant,
        max_gen_tokens: usize,
    ) -> Result<Option<DispatchCtl>, String> {
        // Легаси-маршрутизация ({target: ...}) — только для агентов БЕЗ сигнального
        // контракта. У сигнального агента JSON в ответе — это VALUE сигнала, а не
        // конверт маршрутизации: поле `target` контракта валидатора (root.schema.json)
        // коллизировало с легаси-полем `target` и уводило value-JSON в
        // handle_subagent_call как «несуществующий сабагент» — workflow убивался
        // ложной AGENT_ERROR (инцидент 09.11.2026, dots: value с target-строкой
        // «Тупик при анализе вкладок...»). §00.2: двойное толкование одной структуры
        // устранено конструктивно; финал сигнального агента обслуживают слотовая
        // сборка / try_fallback_signal + guard.
        let legacy_parsed = if self.signal_contract.is_none() {
            parse_orchestrator_response(parse_target)
        } else {
            None
        };
        if let Some(parsed) = legacy_parsed {
            self.action_found = true;
            self.consecutive_incomplete = 0;

            if parsed.target == "reply" || parsed.target == "user" {
                // GUARD «финал без тулов»: JSON-конверт «reply» без единого тула —
                // ретрай с требованием вызвать тул; исчерпание для require_tool —
                // честная ошибка вместо финала.
                match self.final_without_tools_verdict(raw_response) {
                    FinalGuardVerdict::Retry => return Ok(Some(DispatchCtl::Continue)),
                    FinalGuardVerdict::HonestError(err) => {
                        self.final_response = err;
                        self.continuation_raw.clear();
                        self.continuation_mark = None;
                        return Ok(Some(DispatchCtl::Break));
                    }
                    FinalGuardVerdict::Accept => {}
                }
                if parsed.content.is_empty() {
                    self.final_response = if is_continuation {
                        extract_answer_from_combined(combined, response)
                    } else {
                        response.to_string()
                    };
                } else {
                    self.final_response = parsed.content;
                }

                // Ответ завершён обычным текстом — состояние «докачки» больше не нужно.
                // Без сброса следующий вызов парсил бы склеенный combined и терял свежий JSON-конверт.
                self.continuation_raw.clear();
                self.continuation_mark = None;

                return Ok(Some(DispatchCtl::Break));
            }

            // ── Блок сабагента / невалидного target (вынесен в dispatch::handle_subagent_call) ──
            return Ok(Some(self.handle_subagent_call(
                &parsed,
                gen_start,
                raw_response,
                combined,
                is_continuation,
                max_gen_tokens,
            )?));
        }
        Ok(None)
    }

    /// Финализация текстового ответа: фолбэк-экстракция сигнала, GUARD
    /// «финал без действия», сборка `final_response` из combined при докачке.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn finalize_text_answer(
        &mut self,
        response: &str,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
    ) -> Option<DispatchCtl> {
        let preview = safe_truncate(response, 300).replace('\n', " ");
        // Фолбэк-экстракция на кандидате-финале: прежде чем GUARD ретраит
        // сигнального агента за «молчание», честно пробуем извлечь сигнал из
        // его текста (ключ-привязка + required-гейт — мусор не изготавливается,
        // signals.rs). Извлечено → сигнал доставлен, финал принимается как есть.
        if !self.signal_saved {
            if let Some(contract) = self.signal_contract.clone() {
                let candidate = if is_continuation {
                    extract_answer_from_combined(combined, response)
                } else {
                    response.to_string()
                };
                self.try_fallback_signal(&contract, &candidate);
            }
        }
        // GUARD «финал без действия»: финал обычным текстом без целевого
        // действия (единого тула либо обязательного сигнала) — ретрай с честным
        // хинтом (макс. NATIVE_FINAL_RETRIES_MAX / SIGNAL_FINAL_RETRIES_MAX);
        // исчерпание для require_tool-оператора и сигнального агента — честная
        // ошибка вместо финала.
        match self.final_without_tools_verdict(raw_response) {
            FinalGuardVerdict::Retry => return Some(DispatchCtl::Continue),
            FinalGuardVerdict::HonestError(err) => {
                self.final_response = err;
                self.continuation_raw.clear();
                self.continuation_mark = None;
                return Some(DispatchCtl::Break);
            }
            FinalGuardVerdict::Accept => {}
        }
        (self.log_cb)(format!(
            "✅ Агент {} завершил ответом ({} символов): {}",
            self.agent.name,
            response.len(),
            preview
        ));
        self.final_response = if is_continuation {
            extract_answer_from_combined(combined, response)
        } else {
            response.to_string()
        };
        // Финальный ответ извлечён — состояние «докачки» завершено (иначе следующий
        // вызов парсил бы склеенный combined и терял свежий JSON-конверт).
        self.continuation_raw.clear();
        self.continuation_mark = None;

        Some(DispatchCtl::Break)
    }
}
