//! Завершение прогона агента после цикла: hybrid-вердиктный grammar-пасс,
//! Phase 2 JSON-only fallback, детерминированный fallback сигнала, допуш
//! think-тел, SubCall, событие шины и плагины.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Пост-цикловая часть `run_agent_node`: возвращает финальный ответ агента.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finish_agent_run(
        &mut self,
        mem_mode: &str,
        max_gen_tokens: usize,
        invocation_dump: &str,
        start_time: Instant,
        caller_name: Option<&str>,
        last_think_bodies: &[String],
        bodies_pushed: bool,
        out_pending_signal: &mut Option<ChatMessage>,
    ) -> String {
        let engine = self.engine;
        let agent = self.agent;
        let model_params = self.model_params;
        let format_type = self.format_type;
        let log_cb = self.log_cb.clone();
        let status_cb = self.status_cb.clone();

        // ── Hybrid-вердикт: финальный строгий grammar-пасс (qa_diagnost/arch_reviewer) ──
        // Цикл вёл native tools[] БЕЗ грамматики (grammar + tools[] = конфликт).
        // Финальный вердикт агент выдаёт строгим JSON по своей роли: отдельный вызов
        // с per-agent GBNF (hybrid_gbnf), tools отключены, disable_reasoning=true.
        // Если цикл так и не вызвал инструменты — GUARD уже отработал свои ретраи.
        // Пасс существует ради ПРИНУДИТЕЛЬНОЙ грамматики → движку без грамматики
        // он недоступен (иначе это платный запрос без механизма).
        let can_enforce_grammar = engine.supports_grammar();
        if self.hybrid_gbnf.is_some() && !can_enforce_grammar {
            log_cb(format!(
                "⏭ [{}] Hybrid: финальный вердиктный проход отключён — движок не применяет грамматику",
                agent.name
            ));
            self.restore_grammar(false);
        }
        if let Some(hybrid_gbnf) = self.hybrid_gbnf.clone().filter(|_| can_enforce_grammar) {
            log_cb(format!(
                "📜 [{}] Hybrid: финальный вердиктный grammar-пасс ({} символов GBNF)...",
                agent.name,
                hybrid_gbnf.len()
            ));
            self.continuation_raw.clear();
            self.continuation_mark = None;
            // prefill-assistant (по умолчанию) продолжает последний assistant-ход вместо
            // свежего ответа под grammar — закрываем запрос user-ролью.
            if self
                .llm_messages
                .last()
                .map_or(false, |m| m.role == "assistant")
            {
                self.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: "Сформулируй финальный вердикт в строгом JSON по своей роли (schema из системного промпта): только JSON-объект, без пояснений.".to_string(),
                 ..Default::default()});
            }
            engine.set_grammar(Some(GrammarSpec {
                gbnf: Some(hybrid_gbnf),
                json_schema: None,
            }));
            engine.set_tools(None);
            let ctx_label_h = format!("{}:{}#hybrid-verdict", mem_mode, agent.name);
            let verdict_result = engine.generate_chat(
                &self.llm_messages,
                max_gen_tokens,
                model_params,
                format_type,
                true, // disable_reasoning=true: strict-GBNF, думатель не нужен
                self.cancel_flag.clone(),
                &ctx_label_h,
                None,
                |p, _| {
                    status_cb(
                        format!("{} формулирует вердикт...", agent.name),
                        80 + (p * 0.15) as u8,
                    );
                },
                log_cb.clone(),
            );
            match verdict_result {
                Ok(gen) => {
                    let verdict_raw = gen.text.trim().to_string();
                    log_cb(format!(
                        "<<< [{}] Hybrid-вердикт: {} символов, стоп: {}",
                        agent.name,
                        verdict_raw.len(),
                        gen.stop_reason
                    ));
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&verdict_raw) {
                        if v.get("pass").is_some() || v.get("bug_captured").is_some() {
                            self.final_response = verdict_raw;
                            log_cb(format!(
                                "✅ [{}] Вердиктный JSON принят: {}",
                                agent.name,
                                safe_truncate(&self.final_response, 300)
                            ));
                        } else {
                            log_cb(format!("⚠️ [{}] Вердикт: JSON без pass/bug_captured — финальный текст остаётся.", agent.name));
                        }
                    } else {
                        log_cb(format!(
                            "⚠️ [{}] Вердикт: JSON не распарслен — финальный текст остаётся.",
                            agent.name
                        ));
                    }
                }
                Err(e) => {
                    log_cb(format!(
                        "⚠️ [{}] Hybrid-вердикт: ошибка генерации: {}",
                        agent.name, e
                    ));
                }
            }
            self.restore_grammar(false);
        }

        // ── Phase 2: JSON-only fallback для signal-агентов ──
        // Если первый вызов не дал конверт сигнала, делаем второй — с JSON-only
        // грамматикой: модель видит тот же контекст, а грамматика ПРИНУЖДАЕТ к
        // JSON сразу.
        //
        // Механизм повтора — именно грамматика. У движка без грамматики (облачный
        // роутер) повтор не имеет чего принуждать: он деградирует до «ещё один
        // платный запрос с более настойчивой инструкцией». Замерено 15.10.2026:
        // агент Психосоматолог на облаке — 62 секунды и запрос, после которых JSON
        // так и не появился (стоп: length). Поэтому для движка без грамматики
        // повтор запрещён структурно, а не «редко полезен».
        let phase2_pending = !self.signal_saved && self.signal_contract.is_some();
        // Сигнал до Phase 2 не был доставлен — запоминаем ДО вызова, чтобы
        // отличить «Phase 2 спасла провальный прогон» от «сигнал был и так».
        let signal_saved_before_phase2 = self.signal_saved;
        if phase2_pending && !can_enforce_grammar {
            log_cb(format!(
                "⏭ [{}] Phase 2 JSON-fallback отключён: движок не применяет грамматику, \
             повтор не смог бы принудить конверт сигнала — запрос сэкономлен",
                agent.name
            ));
        }
        if phase2_pending && can_enforce_grammar {
            let contract = self
                .signal_contract
                .clone()
                .expect("phase2_pending проверяет signal_contract.is_some()");
            log_cb(format!(
                "🔄 [{}] Phase 2: JSON-only fallback (grammar: envelope-json)...",
                agent.name
            ));

            // Сбрасываем стейт для нового вызова
            self.continuation_raw.clear();
            self.continuation_mark = None;
            self.consecutive_incomplete = 0;
            self.thinking_no_answer = 0;

            // Хвост запроса не должен быть assistant: llama-server с
            // --prefill-assistant (по умолчанию) продолжает последнее
            // assistant-сообщение вместо свежего ответа под grammar (первый
            // фрагмент "<", а не "{"). Закрываем запрос user-ролью.
            if self
                .llm_messages
                .last()
                .map_or(false, |m| m.role == "assistant")
            {
                self.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Размышления завершены. Теперь вызови инструмент emit_signal для ключа '{}' в строгом формате JSON: {{\"tool\": \"emit_signal\", \"arguments\": {{\"key\": \"{}\", \"value\": <значение>}}}}.",
                        contract.key, contract.key
                    ),
                    ..Default::default()
                });
                log_cb(format!(
                    "🎯 [{}] Phase 2 fallback: хвост запроса завершён explicit emit_signal инструкцией",
                    agent.name
                ));
            }

            // Устанавливаем JSON-only grammar
            let json_only_grammar = build_signal_envelope_json_only_grammar(&contract);
            engine.set_grammar(Some(GrammarSpec {
                gbnf: Some(json_only_grammar),
                json_schema: None,
            }));

            // Вызываем LLM — тот же контекст, другая grammar
            let ctx_label_2 = format!("{}:{}#phase2", mem_mode, agent.name);
            let phase2_result = engine.generate_chat(
                &self.llm_messages,
                max_gen_tokens,
                model_params,
                format_type,
                // disable_reasoning=true: без kwarg enable_thinking=false чат-шаблон
                // reasoning-моделей сам открывает think и уводит ВЕСЬ генерат — в том
                // числе grammar-принуждённый конверт — в reasoning_content («думатель
                // без ответа» и на этом fallback; Ornith, 17.10.26). Здесь только
                // движки с грамматикой (облако отсечено выше через can_enforce_grammar).
                true,
                self.cancel_flag.clone(),
                &ctx_label_2,
                None,
                |p, _| {
                    status_cb(
                        format!("{} Phase 2 (JSON)...", agent.name),
                        80 + (p * 0.15) as u8,
                    );
                },
                log_cb.clone(),
            );
            match phase2_result {
                Ok(gen) => {
                    let phase2_response = gen.text.clone();
                    log_cb(format!(
                        "<<< [{}] Phase 2: {} символов, стоп: {}",
                        agent.name,
                        phase2_response.len(),
                        gen.stop_reason
                    ));

                    // Добавляем ответ Phase 2 в историю для парсинга
                    self.llm_messages.push(LlmMessage {
                        role: "assistant".to_string(),
                        content: phase2_response.clone(),
                        ..Default::default()
                    });

                    // Пытаемся распарсить tool call
                    if let Some((tool_name, arguments, thought)) = parse_tool_call(&phase2_response) {
                        if tool_name == "emit_signal" {
                            // Обрабатываем emit_signal через общую функцию
                            let gen_start_2 = Instant::now();
                            let _ = self.handle_emit_signal(
                                &arguments,
                                &thought,
                                gen_start_2,
                                &phase2_response,
                                &phase2_response,
                                &phase2_response,
                                &phase2_response,
                                true,
                                false,
                            );
                        }
                    }

                    if !self.signal_saved {
                        log_cb(format!(
                            "⚠️ [{}] Phase 2: JSON не сгенерирован или невалиден",
                            agent.name
                        ));
                    }
                }
                Err(e) => {
                    log_cb(format!(
                        "⚠️ [{}] Phase 2: ошибка генерации: {}",
                        agent.name, e
                    ));
                }
            }

            // Восстанавливаем оригинальную грамматику (hybrid) для возможных последующих вызовов
            self.restore_grammar(false);
        }

        // ── Детерминированный fallback сигнала (БЕЗ LLM-вызова): агент должен звать
        // emit_signal нативно в своём ответе. Если он этого не сделал, но у агента есть
        // контракт сигнала — пытаемся извлечь значение из текста ответа по допустимым
        // значениям контракта. Это держит маршрутизаторы (в т.ч. без default) в безопасности
        // и исключает пере-вывод значения отдельным вызовом (который терял контекст).
        // (Сборка signal-сообщения — SSOT в RunContext::try_fallback_signal; этот блок
        // добивает пути, минующие GUARD-финал: native-эмит через Break, пустые ответы.)
        if !self.signal_saved {
            if let Some(contract) = self.signal_contract.clone() {
                let final_text = self.final_response.clone();
                if !self.try_fallback_signal(&contract, &final_text) {
                    log_cb(format!("⚠️ Fallback не смог извлечь сигнал '{}' из текста ответа агента '{}' (тип контракта: проверь supporting enum/bool extraction)", contract.key, agent.id));
                }
            }
        }

        // Сигнальные агенты выходят из итерации через DispatchCtl::Break
        // (handle_emit_signal / execute_native_tool_calls) — thought-блок внутри
        // цикла не доходит до пуша, и тела think-блоков (слоты валидатора)
        // терялись из messages[] и SubCall.thinking. Допушиваем здесь одним
        // склеенным сообщением; для обычных текстовых финалов тела уже запушены
        // в цикле (bodies_pushed).
        //
        // Исключение — сигнал спасён ТОЛЬКО через Phase 2: тела провальной
        // попытки и есть та петля мыслей, из-за которой Phase 2 запускалась
        // (обрыв внутри думателя, сессия 1797580660263). Пушить их в чат —
        // выдавать мусор за анализ агента.
        let phase2_rescued = !signal_saved_before_phase2 && self.signal_saved;
        if phase2_rescued {
            log_cb(format!(
                "🧹 [{}] Phase 2 спасла сигнал: оборванные think-тела провальной попытки в чат не отправляются",
                agent.name
            ));
        }
        if should_push_think_bodies(bodies_pushed, signal_saved_before_phase2, self.signal_saved) {
            self.push_thinking_message(
                last_think_bodies,
                "размышление, signal-путь",
                start_time.elapsed().as_secs_f32(),
            );
        }

        // Пустой текстовый ответ при доставленном сигнале (Phase 2 идёт по
        // JSON-only конверту — think-тел нет, analysis пуст): отчёт агента =
        // содержимое сигнала. Иначе SubCall.response и thought-сообщение ноды
        // пустые, а `inject_response` следующего узла получает пустоту.
        if self.final_response.trim().is_empty() {
            if let Some(signal) = &self.pending_signal {
                self.final_response = signal.content.clone();
                log_cb(format!(
                    "📡 [{}] пустой текстовый ответ при доставленном сигнале — в отчёт идёт содержимое сигнала",
                    agent.name
                ));
            }
        }

        if self.depth > 0 {
            let subcall = SubCall {
                agent_name: self.agent.name.clone(),
                prompt: invocation_dump.to_string(),
                response: self.final_response.clone(),
                time_sec: start_time.elapsed().as_secs_f32(),
                tool_calls: std::mem::take(&mut self.tool_calls),
                thinking: self.phase1_thinking.clone(),
            };
            (self.subcall_cb)(&subcall);
            self.all_sub_calls.push(subcall);
        }

        // 4.2: публикуем событие завершения в шину (успех/ошибка + длительность).
        let err = if self.final_response.starts_with("⚠️") {
            Some(self.final_response.clone())
        } else {
            None
        };
        crate::infra::event_bus::global_bus().publish(crate::infra::event_bus::AgentEvent::Finished {
            agent: self.agent.id.clone(),
            namespace: caller_name.unwrap_or("main").to_string(),
            ms: start_time.elapsed().as_millis(),
            error: err,
        });
        // 4.5: плагин-слой — уведомление о завершении агента.
        crate::infra::plugins::global_plugins().on_agent_finish(&self.agent.id, &self.final_response);

        *out_pending_signal = self.pending_signal.take();
        self.final_response.clone()
    }
}
