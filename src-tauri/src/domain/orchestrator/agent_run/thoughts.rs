//! Персист мыслей попытки: одно thought-сообщение на прогон агента.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Пуш think-тел попытки в чат (SSOT `push_thinking_message`): тела из
    /// текста, иначе reasoning-канал движка, иначе thought из частичного JSON.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn push_thoughts_for_attempt(
        &mut self,
        bodies_pushed: &mut bool,
        last_think_bodies: &[String],
        reasoning: &str,
        raw_response: &str,
        combined: &str,
        is_continuation: bool,
        response: &str,
        gen_start: Instant,
    ) {
        if !self.thought_logged && !response.is_empty() {
            // В режиме докачки мысли ищем в накопленном сыром тексте
            let thought_source = if is_continuation {
                combined
            } else {
                raw_response
            };
            // Извлечено до dispatch (покрывает и Break-пути сигнальных агентов).
            // Один прогон = одно thought-сообщение: слоты drafts-блока (валидатор)
            // склеиваются SSOT-методом, а не пушатся по слоту отдельными строками.
            let extracted = last_think_bodies.to_vec();
            *bodies_pushed = self.push_thinking_message(
                &extracted,
                "размышление",
                gen_start.elapsed().as_secs_f32(),
            );
            if extracted.is_empty() && !thought_source.contains("<think") {
                if !reasoning.trim().is_empty() {
                    // Reasoning-парсер движка вынес дум-блоки в отдельный канал
                    // (gen.reasoning): в тексте их нет, extract_think_content
                    // вернул пусто. Мост кормит и SubCall.thinking (валидатор —
                    // глубина 1, SubCall создаётся), и отчёты тестов; пуш
                    // thought-сообщения делает тела видимыми в чате depth 0.
                    // (В режиме докачки reasoning копится последней итерацией —
                    // для одноходовых сигнальных агентов это весь ответ.)
                    let reasoning_body = reasoning.to_string();
                    self.push_thinking_message(
                        std::slice::from_ref(&reasoning_body),
                        "reasoning-канал",
                        gen_start.elapsed().as_secs_f32(),
                    );
                } else if let Some(t) = extract_thought_from_partial_json(thought_source) {
                    self.push_thinking_message(
                        std::slice::from_ref(&t),
                        "размышление",
                        gen_start.elapsed().as_secs_f32(),
                    );
                }
            }
        }
    }
}
