//! Ретраи и перезапуски попытки в цикле агента: рестарт-класс докачки,
//! пустой ответ, думатель без ответа, незавершённое действие, ответ с «...».
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;
use super::*;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Детект рестарта при докачке: модель повторяет НАЧАЛО ответа вместо
    /// продолжения (granite/Spark/LFM-класс, прогоны 04.11.26). Раньше куски
    /// склеивались в combined и мусор шёл дальше в парсер/юзеру. Теперь:
    /// откат докачанных ходов (truncate до continuation_mark) + перегенерация
    /// начисто с выключенным думателем; кап MAX_RESTART_REGENS → честная ошибка
    /// вместо бесконечного цикла. Критерий — SSOT-хелпер
    /// domain::triage::is_continuation_restart (тот же, что в триаж-пробнике
    /// «Продолжение с обрыва» — меряем класс на модели тем же инструментом,
    /// которым лечим).
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn handle_continuation_restart(
        &mut self,
        raw_response: &str,
        force_no_thinking: &std::cell::Cell<bool>,
    ) -> Option<DispatchCtl> {
        let is_continuation = self.continuation_mark.is_some();
        if is_continuation
            && !self.continuation_raw.is_empty()
            && crate::domain::triage::is_continuation_restart(&self.continuation_raw, raw_response)
        {
            self.restart_regens += 1;
            if self.restart_regens > MAX_RESTART_REGENS {
                self.final_response = format!(
                    "{} Агент '{}' повторяет начало ответа вместо продолжения после обрыва (рестарт-класс, {} перегенераций). Невозможно продолжить.",
                    AGENT_ERROR_PREFIX,
                    self.agent.id,
                    self.restart_regens - 1
                );
                return Some(DispatchCtl::Break);
            }
            (self.log_cb)(format!(
                "⚠️ [{}] модель повторяет начало ответа вместо продолжения (рестарт-класс) — откат докачанных ходов и перегенерация начисто ({}/{})",
                self.agent.name, self.restart_regens, MAX_RESTART_REGENS
            ));
            if let Some(mark) = self.continuation_mark {
                self.llm_messages.truncate(mark);
            }
            self.continuation_raw.clear();
            self.continuation_mark = None;
            force_no_thinking.set(true);
            self.llm_messages.push(LlmMessage {
                role: "user".to_string(),
                content: "Ты начал повторять свой ответ с начала вместо продолжения. Не думай: сразу напиши финальный ответ на исходную задачу, компактно, без размышлений и без повторов ранее написанного.".to_string(),
                ..Default::default()
            });
            return Some(DispatchCtl::Continue);
        }
        None
    }

    /// Пустой ответ: успешное завершение answer-докачки, докачка оборванных
    /// размышлений (со стражем застоя), думатель без ответа, пустые попытки.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_empty_response(
        &mut self,
        response: &mut String,
        combined: &str,
        raw_response: &str,
        reasoning: &str,
        stop_reason: &str,
        is_continuation: bool,
        force_no_thinking: &std::cell::Cell<bool>,
        ctx_label: &str,
    ) -> Result<Option<DispatchCtl>, String> {
        if response.trim().is_empty() {
            // ── Инвариант успешного завершения докачки ОТВЕТА (граница №2 ревью
            // специалиста 14.11.26): при активной answer-докачке пустой кусок с
            // EOS — «дописывать нечего», т.е. УСПЕШНОЕ завершение, а не пустая
            // генерация. Раньше такой пустой EOS проваливался в ретрай «пустого
            // ответа» ниже: consecutive_incomplete++, готовый ответ из combined
            // выбрасывался, юзеру уходила ошибка «3 пустых попытки». STOP_WORD —
            // та же механика: модель отдала ход (стоп-последовательность), не
            // дописав ни токена — ответ полон. «Оборванность» combined оценивает
            // SSOT needs_cutoff_continuation: открытый думатель / незакрытый JSON
            // → не успех (докачка/честная ошибка дальше).
            if self.continuation_is_answer
                && is_continuation
                && (stop_reason == "EOS" || stop_reason == "STOP_WORD")
                && !needs_cutoff_continuation(combined, stop_reason)
            {
                (self.log_cb)(format!(
                    "✅ [{}] докачка ответа завершена (пустой кусок, {}) — финализирую накопленный ответ ({} симв.)",
                    self.agent.name,
                    stop_reason,
                    combined.chars().count()
                ));
                *response = extract_answer_from_combined(combined, "");
                // НЕ continue: проваливаемся в штатный путь (гейт → парсер →
                // финальная сборка), который для continuation соберёт финал из
                // combined через extract_answer_from_combined.
            } else if needs_cutoff_continuation(combined, stop_reason) {
            // Обрыв ВНУТРИ размышлений (thinking-модель): продолжаем с места обрыва,
            // а не считаем «пустой попыткой» и не просим генерировать ЗАНОВО.
            // Критерий входа — СОДЕРЖИМОЕ ответа (незакрытый думатель), а не причина
            // остановки: обрыв случается и по лимиту токенов, и по стоп-слову, и по EOS.
                // ── Signal-агент: обрыв ВНУТРИ думателя НЕ докачиваем ──
                // Докачка продлевает петлю: модель дописывает новые черновики
                // вместо конверта сигнала (сессия 1797580660263, msg_16 — 7 блоков
                // «Готово!» на 7186 символов при грамматическом потолке 3000).
                // Структурный выход — Phase 2 в finish_agent_run: JSON-only
                // грамматика (think невозможен) + disable_reasoning=true, тот же
                // контекст. Требуется движок с грамматикой: без неё Phase 2
                // отключена, и докачка остаётся единственным способом завершить
                // ответ — тогда поведение прежнее.
                if signal_think_truncation_decision(
                    self.signal_contract.is_some(),
                    self.engine.supports_grammar(),
                    combined,
                ) {
                    (self.log_cb)(format!(
                        "🛑 [{}] обрыв внутри думателя у signal-агента — докачка отменена, выход в Phase 2 (JSON-only)",
                        self.agent.name
                    ));
                    // Честный ответ на случай, если Phase 2 не спасёт сигнал: без
                    // этой строки finish_agent_run вернул бы пустой Ok("") вместо
                    // ошибки. При успешной Phase 2 finish.rs перезапишет ответ
                    // содержимым сигнала.
                    self.final_response = signal_think_truncation_error(&self.agent.id);
                    self.continuation_raw.clear();
                    self.continuation_mark = None;
                    self.stalled_continuations = 0;
                    self.last_thinking_len = 0;
                    return Ok(Some(DispatchCtl::Break));
                }
                // Умное завершение: серия докачек без прогресса (видимого текста нет,
                // думание перестало расти) = модель зациклилась в думателе — докачку
                // прекращаем и уходим в перегенерацию с хинтом-запретом думателей.
                if self.stalled_continuations >= MAX_STALLED_CONTINUATIONS {
                    (self.log_cb)(format!(
                        "🛑 Докачка забуксовала: {} итераций подряд без роста размышлений и без видимого ответа — выходим из цикла.",
                        self.stalled_continuations
                    ));
                    // Сохраняем накопленные размышления в сессию для Phase 2 fallback
                    let think_text = combined.trim().to_string();
                    self.final_response = format!("{} Агент '{}' застрял в бесконечных размышлениях ({} симв. думателя без ответа).", AGENT_ERROR_PREFIX, self.agent.id, think_text.len());
                    self.stalled_continuations = 0;
                    self.last_thinking_len = 0;
                    return Ok(Some(DispatchCtl::Break));
                } else {
                    // Новая серия докачек (стейт «докачки» сброшен) — стартуем с чистых метрик
                    if self.continuation_mark.is_none() {
                        self.last_thinking_len = 0;
                        self.stalled_continuations = 0;
                    }
                    let thinking_len = combined.chars().count() as isize;
                    let grew = thinking_len - self.last_thinking_len;
                    let raw_before = self.continuation_raw.len();
                    self.continuation_is_answer = false;
                    let exhausted = push_continuation_for_cutoff(
                        &self.log_cb,
                        &self.agent.id,
                        self.engine,
                        self.model_params,
                        self.format_type,
                        self.cancel_flag.clone(),
                        ctx_label,
                        self.stream_meta.clone(),
                        raw_response,
                        false,
                        &mut self.llm_messages,
                        &mut self.continuation_raw,
                        &mut self.continuation_mark,
                        &mut self.continuation_count,
                    )?;
                    if exhausted {
                        self.final_response = format!("{} Агент '{}' не смог завершить размышления после {} докачек (модель упирается в лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id, MAX_CONTINUATIONS);
                        return Ok(Some(DispatchCtl::Break));
                    }
                    self.last_thinking_len = thinking_len;
                    // Компакт размышлений — это прогресс (факты резюмируются в тезисы),
                    // серию «застоя» в этом случае сбрасываем, а не считаем застой.
                    let compacted = self.continuation_raw.len() < raw_before;
                    if !compacted && grew < MIN_THINKING_GROWTH_CHARS {
                        self.stalled_continuations += 1;
                        (self.log_cb)(format!(
                            "⚠️ Докачка #{}: размышления не растут (+{} симв.), видимого ответа нет — застой {}/{}",
                            self.continuation_count, grew, self.stalled_continuations, MAX_STALLED_CONTINUATIONS
                        ));
                    } else {
                        self.stalled_continuations = 0;
                    }
                    return Ok(Some(DispatchCtl::Continue));
                }
            }
            // response-гвард: после финализации докачки выше response непуст —
            // ретрай «пустого ответа» затирал бы готовый ответ (STOP_WORD-кейс).
            if (stop_reason == "STOP_WORD" || stop_reason == "MAX_TOKENS")
                && response.trim().is_empty()
            {
                // Думатель без ответа: размышления НЕ попадают в историю (они уже
                // выброшены движком в отдельное поле), докачки бессмысленны — модель
                // исчерпала лимит на думатель. Повторный вызов с требованием ответа.
                if !reasoning.trim().is_empty() {
                    self.thinking_no_answer += 1;
                    if self.thinking_no_answer >= 3 {
                        self.final_response = format!("{} Агент '{}' 3 раза подряд сгенерировал только размышления без ответа (думатель исчерпал лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                        return Ok(Some(DispatchCtl::Break));
                    }
                    self.continuation_raw.clear();
                    self.continuation_mark = None;
                    if self.thinking_no_answer >= 2 {
                        // Второй провал подряд — отключаем думатель НА УРОВНЕ ЗАПРОСА
                        // (enable_thinking=false), а не текстовым хинтом: модели вроде
                        // Gemma-4 игнорируют просьбы и снова жгут бюджет на мысли.
                        force_no_thinking.set(true);
                        (self.log_cb)(format!(
                            "🧠 Агент '{}' выдал думатель без ответа ({}/3) — ПРИНУДИТЕЛЬНО отключаем думатель на уровне запроса (enable_thinking=false).",
                            self.agent.id, self.thinking_no_answer
                        ));
                    } else {
                        (self.log_cb)(format!(
                            "🧠 Агент '{}' выдал только думатель ({} симв.) без ответа ({}) — повторный вызов с требованием отвечать сразу ({}/3).",
                            self.agent.id,
                            reasoning.chars().count(),
                            stop_reason,
                            self.thinking_no_answer
                        ));
                        self.llm_messages.push(LlmMessage { role: "user".to_string(), content: "Ты потратил весь лимит токенов на внутренние размышления и не дал видимого ответа. На этот раз отвечай СРАЗУ, БЕЗ внутренних размышлений: только итоговый результат.".to_string() , ..Default::default()});
                    }
                    return Ok(Some(DispatchCtl::Continue));
                }
                self.consecutive_incomplete += 1;
                if self.consecutive_incomplete >= 3 {
                    self.final_response = format!("{} Агент '{}' не смог сформировать ответ (3 пустых попытки: стоп-слово/лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                    return Ok(Some(DispatchCtl::Break));
                }
                let hint = if stop_reason == "MAX_TOKENS" {
                    "Твои размышления прерваны из-за лимита токенов. Сгенерируй ответ ЗАНОВО с самого начала. СИЛЬНО СОКРАТИ свои внутренние размышления (максимум 2-3 вывода) и сразу переходи к финальному результату."
                } else {
                    "Ты прервал генерацию. ЗАПРЕЩЕНО начинать с размышлений в тегах (<think, 思考, thinking, <|channel>thought) — они запрещены. Сразу пиши финальный ответ ОБЫЧНЫМ ТЕКСТОМ без JSON."
                };
                self.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: raw_response.to_string(),
                    ..Default::default()
                });
                self.continuation_raw.clear();
                self.continuation_mark = None;
                self.llm_messages.push(LlmMessage {
                    role: "user".to_string(),
                    content: hint.to_string(),
                    ..Default::default()
                });
                return Ok(Some(DispatchCtl::Continue));
            }
        }
        Ok(None)
    }

    /// thinking_no_answer: пустой ответ при непустом reasoning-канале.
    /// МЫСЛИ отвергнутой попытки сюда не попадают: пуш выше работает
    /// только при `!response.is_empty()` (а здесь response пуст по
    /// условию) — порядок блоков утечку уже исключает; явный сброс
    /// буфера ниже дополнительно страхует пост-цикловый допош.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn handle_thinking_no_answer(
        &mut self,
        response: &str,
        reasoning: &str,
        raw_response: &str,
        combined: &str,
        stop_reason: &str,
        is_continuation: bool,
        last_think_bodies: &mut Vec<String>,
        force_no_thinking: &std::cell::Cell<bool>,
    ) -> Option<DispatchCtl> {
        if !self.action_found && response.trim().is_empty() {
            if !reasoning.trim().is_empty() {
                // Только думатель без ответа (движок вернул его отдельным полем):
                // в историю не кладём, докачки не делаем — повторный вызов с ответом.
                // Буфер тел отвергнутой попытки чистим ДО решения: на HonestError
                // (break) пост-цикловый допош не должен отправить их в чат.
                last_think_bodies.clear();
                self.thinking_no_answer += 1;
                if self.thinking_no_answer >= 3 {
                    self.final_response = format!("{} Агент '{}' 3 раза подряд сгенерировал только размышления без ответа (думатель исчерпал лимит токенов). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                    return Some(DispatchCtl::Break);
                }
                self.continuation_raw.clear();
                self.continuation_mark = None;
                if self.thinking_no_answer >= 2 {
                    // Второй провал подряд — отключаем думатель НА УРОВНЕ ЗАПРОСА
                    // (enable_thinking=false), а не текстовым хинтом: модели вроде
                    // Gemma-4 игнорируют просьбы и снова жгут бюджет на мысли.
                    force_no_thinking.set(true);
                    (self.log_cb)(format!(
                        "🧠 Агент '{}' выдал думатель без ответа ({}/3) — ПРИНУДИТЕЛЬНО отключаем думатель на уровне запроса (enable_thinking=false).",
                        self.agent.id, self.thinking_no_answer
                    ));
                } else {
                    (self.log_cb)(format!(
                        "🧠 Агент '{}' выдал только думатель ({} симв.) без ответа ({}) — повторный вызов с требованием отвечать сразу ({}/3).",
                        self.agent.id,
                        reasoning.chars().count(),
                        stop_reason,
                        self.thinking_no_answer
                    ));
                    self.llm_messages.push(LlmMessage { role: "user".to_string(), content: "Ты потратил весь лимит токенов на внутренние размышления и не дал видимого ответа. На этот раз отвечай СРАЗУ, БЕЗ внутренних размышлений: только итоговый результат.".to_string() , ..Default::default()});
                }
                return Some(DispatchCtl::Continue);
            }
            self.consecutive_incomplete += 1;
            if self.consecutive_incomplete >= 5 {
                self.final_response = format!("{} Агент '{}' не смог сформировать ответ (5 пустых попыток). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                return Some(DispatchCtl::Break);
            }
            let hint = if stop_reason == "MAX_TOKENS" || raw_response.contains("<think") {
                "Твои размышления прерваны из-за лимита токенов. Сгенерируй ответ ЗАНОВО с самого начала. СИЛЬНО СОКРАТИ свои внутренние размышления (максимум 2-3 вывода) и сразу переходи к финальному результату."
            } else {
                "Ты прервал генерацию. Продолжи ответ ОБЫЧНЫМ ТЕКСТОМ."
            };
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
                content: hint.to_string(),
                ..Default::default()
            });
            return Some(DispatchCtl::Continue);
        }
        None
    }

    /// Незавершённое действие: JSON-размышление без `target`/`tool` или
    /// неполный JSON-экшен — ретрай с требованием указать действие.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn handle_incomplete_action(
        &mut self,
        parse_target: &str,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
    ) -> Option<DispatchCtl> {
        if !self.action_found && self.has_tools_for_prompt {
            if has_incomplete_json_action(parse_target)
                || has_json_thought_without_action(parse_target)
            {
                self.consecutive_incomplete += 1;
                if self.consecutive_incomplete >= 5 {
                    self.final_response = format!("{} Агент '{}' не смог завершить действие (5 попыток). Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id);
                    return Some(DispatchCtl::Break);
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
                self.llm_messages.push(LlmMessage { role: "user".to_string(), content: "Ты начал размышлять в JSON, но не указал действие. Пиши кратко и СРАЗУ укажи \"target\" или \"tool\".".to_string() , ..Default::default()});
                return Some(DispatchCtl::Continue);
            }
        }
        None
    }

    /// Артефакт докачки: ответ начался с многоточия — модель продолжила
    /// оборванный думатель вместо самостоятельного ответа, начало потеряно.
    /// НЕ финализируем и НЕ перегенерируем всё с нуля: хвост уже в истории
    /// (assistant), просим написать ответ С НАЧАЛА — результат не теряется.
    /// Проверяем именно то, что станет финальным ответом (после вырезки
    /// думателя), т.к. сырой текст может начинаться с маркеров размышлений.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn handle_ellipsis_restart(
        &mut self,
        combined: &str,
        response: &str,
        raw_response: &str,
    ) -> Option<DispatchCtl> {
        let (_, split_answer) = split_thinking_and_answer(combined);
        if !self.action_found
            && starts_with_ellipsis(&split_answer)
            && self.continuation_restarts < MAX_CONTINUATION_RESTARTS
            && !response.trim().is_empty()
        {
            self.continuation_restarts += 1;
            (self.log_cb)(format!(
                "⚠️ [{}] ответ начался с обрыва размышлений («...») — перезапуск ответа с начала (#{}/{}), хвост сохранён в истории",
                self.agent.name, self.continuation_restarts, MAX_CONTINUATION_RESTARTS
            ));
            self.llm_messages.push(LlmMessage {
                role: "assistant".to_string(),
                content: raw_response.to_string(),
                ..Default::default()
            });
            // Ответ будет писаться заново — состояние «докачки» сбрасываем,
            // чтобы следующий вызов не склеивал старый оборванный combined.
            self.continuation_raw.clear();
            self.continuation_mark = None;
            self.llm_messages.push(LlmMessage { role: "user".to_string(), content:
                "⚠️ Твой финальный ответ начался с многоточия — это продолжение оборванных размышлений, а не самостоятельный ответ. Напиши финальный ответ ЗАНОВО с самого начала: вступление и ВСЕ пункты по порядку. Твой текст после многоточия уже сохранён в истории — не повторяй и не продолжай его, не начинай с «...». Начни с полного первого пункта."
                .to_string()
            , ..Default::default()});
            return Some(DispatchCtl::Continue);
        }
        None
    }
}
