//! Обёртка генерации LLM с детектом переполнения контекста и повтором.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;
use super::*;

/// Первая непустая строка текста ошибки (для честных сообщений юзеру).
fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or(s).trim()
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Обёртка генерации с детектом переполнения контекста и повтором (item 4).
    /// Расчёт disable_reasoning — в resolve_disable_reasoning(): signal-контракт
    /// на локальном движке принудительно без внешнего think (причина —
    /// «думатель без ответа» на Ornith, 17.10.26).
    /// tool_choice — ТОЛЬКО из SSOT: следование wire-инварианту «нет тулов —
    /// нет tool_choice» (инцидент 20.10.2026, пустой стрим ×3 у validator).
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn generate_with_retries(
        &mut self,
        iter: usize,
        max_gen_tokens: usize,
        attachments: &[ChatAttachment],
        force_no_thinking: bool,
        has_agent_grammar: bool,
        uses_method_3: bool,
        has_native_tools: bool,
        ctx_label: &str,
    ) -> Result<GenerationResult, String> {
        // Локальные копии полей — чтобы замыкание не держало `self` целиком
        // (иначе `&mut self.llm_messages` в ветке усечения конфликтует с ним).
        let engine = self.engine;
        let agent = self.agent;
        let model_params = self.model_params;
        let format_type = self.format_type;
        let cancel_flag = self.cancel_flag.clone();
        let status_cb = self.status_cb.clone();
        let log_cb = self.log_cb.clone();
        let enforce_tool_choice = resolve_enforce_tool_choice(has_native_tools);
        let attempt_generate = |msgs: &[LlmMessage]| -> Result<GenerationResult, String> {
            // `agent.disable_reasoning` — явный выбор агента: у reasoning-моделей
            // размышление идёт ОТДЕЛЬНЫМ каналом, грамматика его не ограничивает,
            // и весь `n_predict` может уйти в think — тогда конверт сигнала не
            // появится вовсе (измерено на `tasks/09.10.26 …md` §7: слой вернул
            // 0 токенов ответа и 2042 токена думателя). Агент, которому формат
            // важнее рассуждения, объявляет это во frontmatter.
            let disable_reasoning = resolve_disable_reasoning(
                force_no_thinking,
                has_agent_grammar,
                agent.disable_reasoning,
                uses_method_3,
                engine.is_cloud(),
            );
            if !attachments.is_empty() && (engine.is_multimodal() || engine.is_cloud()) {
                engine.generate_chat_multimodal(
                    msgs,
                    &attachments,
                    max_gen_tokens,
                    model_params,
                    format_type,
                    disable_reasoning,
                    cancel_flag.clone(),
                    ctx_label,
                    enforce_tool_choice,
                    |p, _| {
                        status_cb(
                            format!("{} обрабатывает медиа (Шаг {})...", agent.name, iter),
                            20 + (p * 0.1) as u8,
                        );
                    },
                    log_cb.clone(),
                )
            } else {
                engine.generate_chat(
                    msgs,
                    max_gen_tokens,
                    model_params,
                    format_type,
                    disable_reasoning,
                    cancel_flag.clone(),
                    ctx_label,
                    enforce_tool_choice,
                    |p, _| {
                        status_cb(
                            format!("{} думает (Шаг {})...", agent.name, iter),
                            20 + (p * 0.1) as u8,
                        );
                    },
                    log_cb.clone(),
                )
            }
        };

        // Повторять генерацию при переполнении контекста бессмысленно: вложения
        // мы не обрезаем (их нельзя), а обрезка текста на десятки символов не
        // меняет картину. Поэтому ограничиваем число попыток (иначе был
        // бесконечный цикл с вечным прогрессбаром).
        const MAX_OVERFLOW_RETRIES: u32 = 2;
        let mut overflow_retries: u32 = 0;
        let gen: GenerationResult = loop {
            match attempt_generate(&self.llm_messages) {
                Ok(g) => break g,
                Err(e) => {
                    // Облачный транспорт: ретраи живут В ГЕЙТВЕЕ (единая точка
                    // для всех клиентов — King Orch, харнесс, другие тулы).
                    // Хост их не дублирует: каждый повтор здесь — это ещё один
                    // полный 20-попыточный бюджет гейтвея и повторная оплата
                    // промпта. После исчерпания гейтвея ошибка честная и
                    // окончательная (вердикт эксперта 30.11.2026).
                    if crate::infra::is_cloud_empty_stream_error(&e)
                        || crate::infra::is_cloud_truncated_error(&e)
                        || crate::infra::is_cloud_in_stream_error(&e)
                        || crate::infra::is_cloud_timeout_error(&e)
                        || crate::infra::is_cloud_retryable_transport_error(&e)
                    {
                        // Финалы честно различают классы: квота сюда не
                        // относится (429 не retryable — другой путь), а
                        // виновная сторона (релей/провайдер) уже названа в
                        // тексте гейтвея и повторяется дословно (first_line).
                        log::error!(
                            "[{}] Облачный транспорт после повторов гейтвея: {}",
                            ctx_label,
                            e
                        );
                        let head = first_line(&e);
                        let hint = if crate::infra::is_cloud_timeout_error(&e) {
                            "Облако молчало дольше порога тишины — очередь провайдера или \
                             потерянный канал. Попробуйте ещё раз или смените модель."
                        } else if crate::infra::is_cloud_truncated_error(&e) {
                            "Провайдер оборвал ответ на середине — часть ответа потеряна \
                             и не принимается. Попробуйте ещё раз или смените модель."
                        } else if crate::infra::is_cloud_empty_stream_error(&e) {
                            "Облако вернуло пустой ответ — проверьте релей в дашборде \
                             гейтвея или смените модель."
                        } else if crate::infra::is_cloud_in_stream_error(&e) {
                            "Гейтвей сообщил ошибку внутри потока после всех повторов — \
                             причина в тексте ошибки выше."
                        } else {
                            "Транспортная недоступность после повторов гейтвея (релей, \
                             прокси или сам провайдер — виновная сторона названа в \
                             тексте выше). Попробуйте позже или смените модель."
                        };
                        return Err(format!(
                            "☁️ Облачный запрос не выполнен после повторов гейтвея: {head}. {hint}"
                        ));
                    }
                    // Сервер упал/оборвался — обрезка текста тут не поможет.
                    // Повторяем только если движок снова здоров (это может быть
                    // краш конкретного запроса), иначе падаем сразу.
                    if is_server_unavailable(&e) {
                        if !engine.is_alive() {
                            log_cb(format!("✖️ Движок LLM недоступен: {}", e));
                            log::error!(
                                "[{}] LLM-вызов провален: движок недоступен: {}",
                                ctx_label,
                                e
                            );
                            return Err(format!(
                                "Движок LLM недоступен ({}). Перезапустите чат или выберите другую модель.",
                                first_line(&e)
                            ));
                        }
                        if overflow_retries >= MAX_OVERFLOW_RETRIES {
                            log::error!("[{}] Сервер недоступен после попыток: {}", ctx_label, e);
                            return Err(format!("Движок LLM потерял связь: {}", first_line(&e)));
                        }
                        overflow_retries += 1;
                        log_cb(format!(
                            "🔄 Движок LLM ответил не с первого раза (попытка {}/{}) — повторяю.",
                            overflow_retries,
                            MAX_OVERFLOW_RETRIES
                        ));
                        continue;
                    }
                    if is_context_overflow(&e) {
                        if overflow_retries >= MAX_OVERFLOW_RETRIES {
                            log::error!(
                                "[{}] Переполнение контекста не устраняется обрезкой: {}",
                                ctx_label,
                                e
                            );
                            return Err(format!(
                                "Запрос не помещается в контекст модели: {}. Сократите текст запроса или уменьшите число изображений.",
                                first_line(&e)
                            ));
                        }
                        overflow_retries += 1;
                        log_cb(format!(
                            "⚠️ Переполнение контекста при генерации ({}). Усечение крупнейшего сообщения и повтор.",
                            e
                        ));
                        // Бюджет усечения — от ЖЕЛЕЗНОГО потолка (спец
                        // 21.11.2026, 07-ответ.md), не от временного слота:
                        // переполнение сюда доходит только когда данные не
                        // влезают в потолок (step-up движка уже сработал).
                        let budget = engine
                            .hardware_ctx_limit()
                            .saturating_sub(max_gen_tokens as u32)
                            as usize;
                        let tc = |msgs: &[LlmMessage]| -> usize {
                            engine
                                .get_tokens_count(msgs, format_type)
                                .unwrap_or_else(|_| {
                                    msgs.iter().map(|m| m.content.chars().count() / 2).sum()
                                })
                        };
                        if truncate_largest(&mut self.llm_messages, budget, tc, |m| log_cb(m)) {
                            continue;
                        }
                        // Задание неприкосновенно (Шаг 1): усечь нечего — резать task
                        // запрещено. Честный отказ вместо свёртки данных запроса
                        // (модель с «данных нет» из-за невидимой свёртки — главный
                        // симптом кейса 1793228120713).
                        let total_tokens = tc(&self.llm_messages);
                        log::error!(
                            "[{}] Промпт не помещается в контекст: ~{} ток при доступных {} (потолок железа {} − max_gen {}).",
                            ctx_label,
                            total_tokens,
                            budget,
                            engine.hardware_ctx_limit(),
                            max_gen_tokens
                        );
                        return Err(format!(
                            "Запрос для агента '{}' (~{} токенов) не помещается в контекст модели (доступно ~{} токенов после резерва генерации). Данные задания не сворачиваются. Выберите модель с большим контекстом, уменьшите объём данных в запросе или укоротите историю диалога.",
                            ctx_label, total_tokens, budget
                        ));
                    }
                    // Таймаут обмена с движком: текст НЕ виноват, поэтому
                    // усечение не помогает — уменьшать контекст бессмысленно.
                    // Повтор делаем один раз и без обрезки: за это время слот
                    // движка мог освободиться.
                    if is_stream_timeout(&e) {
                        if overflow_retries >= 1 {
                            log::error!("[{}] Таймаут обмена с движком не прошёл: {}", ctx_label, e);
                            return Err(format!(
                                "Движок LLM не отвечает: {}. Попробуйте ещё раз или выберите модель поменьше.",
                                first_line(&e)
                            ));
                        }
                        overflow_retries += 1;
                        log_cb(format!(
                            "⏳ Движок не отдал результат вовремя ({}) — повторяю запрос без сокращения текста.",
                            first_line(&e)
                        ));
                        continue;
                    }
                    return Err(e);
                }
            }
        };
        Ok(gen)
    }
}
