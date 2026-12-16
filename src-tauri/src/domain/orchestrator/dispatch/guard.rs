//! GUARD «финал без действия»: чистые вердикты (`FinalGuardVerdict` /
//! `FinalGuardInput` / `final_guard_decision`) и их применение к состоянию
//! цикла (`RunContext::final_without_tools_verdict`).
//!
//! Перенос из `dispatch.rs` (декомпозиция 17.12.2026) — логика не менялась.

use super::*;
use crate::domain::signals::is_slot_verdict_contract;
use super::signals::signal_retry_texts;

/// Вердикт GUARD «финал без действия» для текущего ответа агента.
pub(crate) enum FinalGuardVerdict {
    /// Ретрай: ответ не принят, честный хинт уже в истории (тул / сигнал).
    Retry,
    /// Ретраи исчерпаны, контракт требует тула или обязательного сигнала —
    /// текст НЕ принимается. Несёт готовый честный `AGENT_ERROR_PREFIX`-текст
    /// для `final_response`.
    HonestError(String),
    /// Нарушения нет (инструменты использовались / сигнал доставлен / тулов
    /// нет / контракты не объявлены) либо native-fallback после исчерпания —
    /// текст принимается.
    Accept,
}

/// Вход GUARD — чистые состояния цикла (функция тестируется без RunContext).
#[derive(Clone)]
pub(crate) struct FinalGuardInput {
    pub native_tools_present: bool,
    pub native_used: bool,
    pub prompt_tool_used: bool,
    pub require_tool_call: bool,
    pub has_tools_for_prompt: bool,
    pub retries_used: usize,
    pub agent_id: String,
    pub agent_tools: String,
    // ── контракт сигнала (emit_signal) — приоритетнее тул-контрактов ──
    pub signal_contract_present: bool,
    pub signal_saved: bool,
    pub signal_key: String,
    pub signal_retries_used: usize,
}

/// Решение GUARD «финал без действия».
///
/// Три контракта, одно состояние нарушения — «ответ текстом, целевое действие
/// не выполнено»: (а) у сигнального агента не доставлен обязательный сигнал
/// (`emit_signal`), (б) native-агент с тулами на wire, (в) агент с
/// `require_tool_call: true` (состояние «инструмент вызван» единое —
/// `native_used || prompt_tool_used`, канал не важен). Сигнальная ветка
/// приоритетнее: сигнал — целевой результат агента, его отсутствие нельзя
/// «принять текстом» (вердикта не было вовсе; §00.2 — отсутствующая
/// информация не принимается за успех). Ретраи ограничены
/// (`SIGNAL_FINAL_RETRIES_MAX` / `NATIVE_FINAL_RETRIES_MAX`); после исчерпания
/// native принимает текст (исторический fallback), а сигнальный и
/// require_tool-оператор получают честную ошибку: принимать молчание как
/// успех = тихая подмена.
pub(crate) fn final_guard_decision(input: FinalGuardInput) -> FinalGuardVerdict {
    let signal_violation = input.signal_contract_present && !input.signal_saved;
    if signal_violation {
        if input.signal_retries_used < SIGNAL_FINAL_RETRIES_MAX {
            return FinalGuardVerdict::Retry;
        }
        return FinalGuardVerdict::HonestError(format!(
            "{} Агент '{}' завершил работу без обязательного сигнала '{}' — вердикта не было ни в одной из {} попыток (ответы не содержали доставляемого результата). Задача не выполнена.",
            AGENT_ERROR_PREFIX,
            input.agent_id,
            input.signal_key,
            input.signal_retries_used + 1
        ));
    }
    let any_tool_used = input.native_used || input.prompt_tool_used;
    let native_violation = input.native_tools_present && !any_tool_used;
    let prompt_violation = input.require_tool_call && input.has_tools_for_prompt && !any_tool_used;
    if !native_violation && !prompt_violation {
        return FinalGuardVerdict::Accept;
    }
    if input.retries_used < NATIVE_FINAL_RETRIES_MAX {
        return FinalGuardVerdict::Retry;
    }
    if input.require_tool_call {
        FinalGuardVerdict::HonestError(format!(
            "{} Агент '{}' не вызвал ни одного инструмента за {} попыток (обязателен вызов тулов: {}). Задача не выполнена.",
            AGENT_ERROR_PREFIX, input.agent_id, NATIVE_FINAL_RETRIES_MAX, input.agent_tools
        ))
    } else {
        FinalGuardVerdict::Accept
    }
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// GUARD «финал без действия»: вердикт для текущего ответа.
    ///
    /// Три контракта, одно нарушение — «ответ текстом, целевое действие не
    /// выполнено»: (а) сигнальный агент не доставил обязательный сигнал
    /// (emit_signal), (б) native-агент с тулами на wire, (в) агент, объявивший
    /// `require_tool_call: true` (тул-оператор). Единая точка: ретрай с честным
    /// хинтом, пока не исчерпаны `SIGNAL_FINAL_RETRIES_MAX` /
    /// `NATIVE_FINAL_RETRIES_MAX`; после исчерпания native принимает текст
    /// (исторический fallback), сигнальный и require_tool-операторы получают
    /// честную `AGENT_ERROR_PREFIX`-ошибку — «тихий успех» без целевого
    /// результата невозможен. Каждый ретрай кладёт маркер-«мысль» в
    /// messages[]: владелец видит отказ модели в цепочке действий (09.11.2026).
    pub(crate) fn final_without_tools_verdict(&mut self, raw_response: &str) -> FinalGuardVerdict {
        let signal_violation = self.signal_contract.is_some() && !self.signal_saved;
        let signal_key = self
            .signal_contract
            .as_ref()
            .map_or(String::new(), |c| c.key.clone());
        let decision = final_guard_decision(FinalGuardInput {
            native_tools_present: self.native_tools.as_ref().is_some_and(|t| !t.is_empty()),
            native_used: self.native_used,
            prompt_tool_used: self.prompt_tool_used,
            require_tool_call: self.agent.require_tool_call,
            has_tools_for_prompt: self.has_tools_for_prompt,
            retries_used: self.native_final_retries,
            agent_id: self.agent.id.clone(),
            agent_tools: self.agent.tools.join(", "),
            signal_contract_present: self.signal_contract.is_some(),
            signal_saved: self.signal_saved,
            signal_retries_used: self.signal_final_retries,
            signal_key,
        });
        match decision {
            FinalGuardVerdict::Retry => {
                self.action_found = true;
                self.continuation_raw.clear();
                self.continuation_mark = None;
                self.llm_messages.push(LlmMessage {
                    role: "assistant".to_string(),
                    content: raw_response.to_string(),
                    ..Default::default()
                });
                if signal_violation {
                    self.signal_final_retries += 1;
                    let attempt = self.signal_final_retries;
                    let key = self
                        .signal_contract
                        .as_ref()
                        .map_or(String::new(), |c| c.key.clone());
                    let slot_mode = self
                        .signal_contract
                        .as_ref()
                        .is_some_and(|c| is_slot_verdict_contract(&c.value_schema));
                    // Тексты — чистой функцией ДО мутаций self (borrowck: иммутабельный
                    // заём контракта не пересекается с push'ами ниже).
                    let (marker, hint) = match self.signal_contract.as_ref() {
                        Some(contract) => signal_retry_texts(contract, attempt),
                        None => (String::new(), String::new()),
                    };
                    // Маркер в цепочку действий: юзер видит отказ модели.
                    self.messages.push(ChatMessage {
                        id: Some(format!("msg_{}", *self.msg_counter)),
                        msg_type: "thought".to_string(),
                        content: marker,
                        sub_calls: None,
                        author: Some(self.agent.id.clone()),
                        model: Some(extract_model_filename(self.engine.model_path())),
                        time_sec: None,
                        attachments: None,
                        phase: Some(1),
                        author_name: Some(self.agent.name.clone()),
                    });
                    *self.msg_counter += 1;
                    self.llm_messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: hint,
                        ..Default::default()
                    });
                    (self.log_cb)(format!(
                        "🧤 [{}] GUARD: финал без обязательного сигнала '{}' ({}/{}) — ретрай {}",
                        self.agent.name,
                        key,
                        attempt,
                        SIGNAL_FINAL_RETRIES_MAX,
                        if slot_mode {
                            "с требованием достроить слотовые вердикты"
                        } else {
                            "с требованием выдать emit_signal"
                        }
                    ));
                } else {
                    self.native_final_retries += 1;
                    self.llm_messages.push(LlmMessage {
                        role: "user".to_string(),
                        content: "⚠️ Ты не использовал НИ ОДИН доступный инструмент, а задача требует их применения. Изучи задачу и вызови ПОДХОДЯЩИЙ ИНСТРУМЕНТ из списка (аргументы — валидный JSON). Сначала фактический результат инструмента, потом итоговый ответ.".to_string(),
                     ..Default::default()});
                    (self.log_cb)(format!("🧤 [{}] GUARD: финал без единого вызова инструмента ({}/{}) — ретрай с требованием вызвать тул", self.agent.name, self.native_final_retries, NATIVE_FINAL_RETRIES_MAX));
                }
            }
            FinalGuardVerdict::HonestError(ref msg) => {
                if signal_violation {
                    (self.log_cb)(format!("🧤 [{}] GUARD: ретраи исчерпаны, сигнал '{}' так и не доставлен — вердикта не было, честная ошибка вместо финала", self.agent.name, self.signal_contract.as_ref().map_or(String::new(), |c| c.key.clone())));
                } else {
                    (self.log_cb)(format!("🧤 [{}] GUARD: ретраи исчерпаны, инструмент так и не вызван — честная ошибка вместо финала", self.agent.name));
                }
                log::error!("{}", msg);
            }
            FinalGuardVerdict::Accept => {}
        }
        decision
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    fn input() -> FinalGuardInput {
        FinalGuardInput {
            native_tools_present: false,
            native_used: false,
            prompt_tool_used: false,
            require_tool_call: false,
            has_tools_for_prompt: false,
            retries_used: 0,
            agent_id: "video_maker".to_string(),
            agent_tools: "generate_video".to_string(),
            signal_contract_present: false,
            signal_saved: false,
            signal_key: String::new(),
            signal_retries_used: 0,
        }
    }

    /// Native-агент без тулов: 2 ретрая → исчерпание → исторический fallback
    /// (текст принимается) — поведение до PRP не изменено.
    #[test]
    fn native_without_tools_retries_then_fallback_accept() {
        let mut i = input();
        i.native_tools_present = true;
        i.has_tools_for_prompt = false;

        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Retry));
        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Retry));

        i.retries_used = NATIVE_FINAL_RETRIES_MAX;
        assert!(
            matches!(final_guard_decision(i), FinalGuardVerdict::Accept),
            "после исчерпания ретраев native-fallback обязан сохраниться"
        );
    }

    /// Require_tool-оператор: 2 ретрая → исчерпание → ЧЕСТНАЯ ошибка,
    /// НИКОГДА не «успех» без вызванного тула.
    #[test]
    fn require_tool_without_tools_retries_then_honest_error() {
        let mut i = input();
        i.require_tool_call = true;
        i.has_tools_for_prompt = true;

        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Retry));
        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Retry));

        i.retries_used = NATIVE_FINAL_RETRIES_MAX;
        match final_guard_decision(i) {
            FinalGuardVerdict::HonestError(msg) => {
                assert!(msg.contains(AGENT_ERROR_PREFIX), "честная ошибка обязана нести префикс: {msg}");
                assert!(msg.contains("generate_video"), "ошибка обязана перечислять обязательные тулы: {msg}");
                assert!(msg.contains("Задача не выполнена"), "{msg}");
            }
            other => panic!("ожидалась HonestError, получено: {:?}", matches!(other, FinalGuardVerdict::Accept)),
        }
    }

    /// Один успешный вызов тула (любой канал) — guard не мешает легитимному
    /// финалу «после тула», даже если до этого были неудачные попытки.
    #[test]
    fn one_successful_tool_disarms_guard() {
        let mut i = input();
        i.require_tool_call = true;
        i.has_tools_for_prompt = true;
        i.prompt_tool_used = true;
        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Accept));

        i.prompt_tool_used = false;
        i.native_tools_present = true;
        i.native_used = true;
        assert!(matches!(final_guard_decision(i), FinalGuardVerdict::Accept));
    }

    /// Флаг без тулов (ошибка автора агента) НЕ ставит агента в ловушку:
    /// требовать вызвать инструмент, которого не существует, — бред.
    #[test]
    fn require_tool_without_any_tools_never_traps() {
        let mut i = input();
        i.require_tool_call = true;
        i.has_tools_for_prompt = false;
        i.retries_used = 0;
        assert!(matches!(final_guard_decision(i), FinalGuardVerdict::Accept));
    }

    /// Обычный чат-агент (никаких контрактов) — guard всегда Accept.
    #[test]
    fn chat_agent_unaffected() {
        assert!(matches!(final_guard_decision(input()), FinalGuardVerdict::Accept));
    }

    /// Сигнальный агент без доставленного сигнала: 2 ретрая с фидбэком →
    /// исчерпание → ЧЕСТНАЯ ошибка «вердикта не было» (решение владельца
    /// 09.11.2026: принимать прозу за вердикт = ложь).
    #[test]
    fn signal_agent_without_signal_retries_then_honest_error() {
        let mut i = input();
        i.signal_contract_present = true;
        i.signal_key = "validator_report".to_string();

        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Retry));
        assert!(matches!(final_guard_decision(i.clone()), FinalGuardVerdict::Retry));

        i.signal_retries_used = SIGNAL_FINAL_RETRIES_MAX;
        match final_guard_decision(i) {
            FinalGuardVerdict::HonestError(msg) => {
                assert!(msg.contains(AGENT_ERROR_PREFIX), "честная ошибка обязана нести префикс: {msg}");
                assert!(msg.contains("validator_report"), "ошибка обязана называть ключ сигнала: {msg}");
                assert!(msg.contains("вердикта не было"), "{msg}");
                assert!(msg.contains("Задача не выполнена"), "{msg}");
            }
            other => panic!("ожидалась HonestError, получено: {:?}", matches!(other, FinalGuardVerdict::Accept)),
        }
    }

    /// Доставленный сигнал снимает нарушение: финал текстом ПОСЛЕ emit_signal
    /// легитимен (агент завершил ответом после вызова тула).
    #[test]
    fn delivered_signal_disarms_signal_guard() {
        let mut i = input();
        i.signal_contract_present = true;
        i.signal_saved = true;
        assert!(matches!(final_guard_decision(i), FinalGuardVerdict::Accept));
    }

    /// Сигнальное нарушение приоритетнее тул-контрактов: сигнальный агент,
    /// вызвавший тулы, но не доставивший сигнал, всё равно ретраится —
    /// сигнал есть целевой результат (§00.2).
    #[test]
    fn signal_violation_takes_precedence_over_tool_contracts() {
        let mut i = input();
        i.signal_contract_present = true;
        i.native_tools_present = true;
        i.native_used = true;
        i.require_tool_call = true;
        i.has_tools_for_prompt = true;
        i.prompt_tool_used = true;
        assert!(matches!(final_guard_decision(i), FinalGuardVerdict::Retry));
    }
}
