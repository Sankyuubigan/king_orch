//! Переполнение контекста в цикле агента: усечение истории до железного
//! потолка перед каждым LLM-вызовом.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Усечение контекста до железного потолка перед LLM-вызовом.
    /// Бюджет — от ЖЕЛЕЗНОГО потолка (спец 21.11.2026, 07-ответ.md),
    /// не от активного слота: слот ниже потолка — норма (тир-селекция
    /// ради экономии VRAM), переполнение слота ловит step-up движка.
    /// Усечение истории включается только когда данные не влезают в
    /// железо в принципе.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn trim_context_to_ceiling(&mut self, max_gen_tokens: usize) {
        let engine = self.engine;
        let format_type = self.format_type;
        let log_cb = self.log_cb.clone();
        let mut ideal_ctx;
        loop {
            let current_tokens = engine
                .get_tokens_count(&self.llm_messages, format_type)
                .unwrap_or(0);
            // Бюджет — от ЖЕЛЕЗНОГО потолка (спец 21.11.2026, 07-ответ.md),
            // не от активного слота: слот ниже потолка — норма (тир-селекция
            // ради экономии VRAM), переполнение слота ловит step-up движка.
            // Усечение истории включается только когда данные не влезают в
            // железо в принципе.
            let ceiling = engine.hardware_ctx_limit();
            ideal_ctx = (current_tokens as u32 + max_gen_tokens as u32 + 128).min(ceiling);

            if current_tokens + max_gen_tokens <= ideal_ctx as usize || self.llm_messages.len() <= 2
            {
                if engine.is_cloud() {
                    // У облака нет KV-кэша и VRAM-резерва: печать «Резерв: N»
                    // вводила в заблуждение при разборе облачных инцидентов
                    // (24.10.2026). Бюджет — семантика локального движка.
                    log_cb(
                        "📊 Память (облако): KV-кэш не выделяется, генерация без лимита (бюджет на cloud-wire не передаётся)"
                            .to_string(),
                    );
                } else {
                    log_cb(format!(
                        "📊 Память: промпт {} + резерв {} ≤ потолка железа {} (слот {} — переполнение слота ловит step-up движка, историю не трогаем)",
                        current_tokens, max_gen_tokens, ceiling, engine.global_ctx_limit()
                    ));
                }
                break;
            }
            if self.llm_messages.len() > 2 {
                // Кандидаты на удаление: НЕ закреплённые (pinned — фрейм
                // агента), НЕ узел [СЖАТАЯ ИСТОРИЯ] (продукт сжатия), НЕ task
                // текущего прогона (последний элемент) и НЕ последняя
                // РЕАЛЬНАЯ реплика пользователя (спец 21.11.2026: в графе
                // последний user — заглушка «Выполни задачу.», текст юзера —
                // раньше). Не рвать пару: если удаляемый — результат
                // инструмента, а сразу следующий — его ассистент, дропаем
                // ассистента (сохранить результат без вызова нельзя, вызов
                // идёт ПЕРЕД результатом).
                let protected_head =
                    1 + self
                        .llm_messages
                        .iter()
                        .skip(1)
                        .take_while(|m| m.is_pinned())
                        .count();
                let last_user = last_real_user_idx(&self.llm_messages);
                let mut idx = None;
                for i in protected_head..self.llm_messages.len().saturating_sub(1) {
                    let m = &self.llm_messages[i];
                    if m.is_pinned()
                        || m.content.contains("[СЖАТАЯ ИСТОРИЯ]")
                        || Some(i) == last_user
                    {
                        continue;
                    }
                    if m.content.contains("[РЕЗУЛЬТАТ ИНСТРУМЕНТА")
                        && i + 1 < self.llm_messages.len() - 1
                        && self.llm_messages[i + 1].role == "assistant"
                        && !self.llm_messages[i + 1].is_pinned()
                        && Some(i + 1) != last_user
                    {
                        idx = Some(i + 1);
                    } else {
                        idx = Some(i);
                    }
                    break;
                }
                match idx {
                    Some(i) => {
                        let removed = &self.llm_messages[i];
                        let chars = removed.content.chars().count();
                        let snippet: String = removed.content.chars().take(120).collect();
                        log_cb(format!(
                            "⚠️ Превышен потолок железа: промпт {} + генерация {} > доступных {}. Удалено старое сообщение [{}], {} симв.: {}",
                            current_tokens, max_gen_tokens, ceiling, removed.role, chars,
                            if chars > 120 { format!("{}…", snippet) } else { snippet }
                        ));
                        self.llm_messages.remove(i);
                    }
                    None => {
                        // Резать нечего — все инварианты живы. Честный выход
                        // из цикла: дальше снапшот и честный отказ движка
                        // при переполнении (тихой потери инвариантов нет).
                        log_cb(
                            "⚠️ Превышен потолок железа, но резать нечего: история защищена инвариантами (фрейм, сжатая история, последняя реплика юзера, task)."
                                .to_string(),
                        );
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }
}
