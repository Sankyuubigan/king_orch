//! Чистые вердикты цикла агента: ошибка агента, `disable_reasoning`,
//! `tool_choice`, перехват принудительного обрыва reasoning-канала.
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;

/// True, если текст — сообщение об ошибке агента (workflow должен остановиться fail-fast).
pub(crate) fn is_agent_error(text: &str) -> bool {
    text.trim_start().starts_with(AGENT_ERROR_PREFIX)
}

/// Итоговый `disable_reasoning` (управляет `chat_template_kwargs {"enable_thinking": false}`)
/// для одного LLM-вызова агента.
///
/// Правила:
/// - жёсткий формат вывода (per-agent GBNF, а с 17.10.26 и `signal_contract`)
///   на ЛОКАЛЬНОМ движке — думатель отключается: чат-шаблоны reasoning-моделей
///   без этого сами открывают think, и весь грамматически валидный генерат
///   уходит в `reasoning_content` («думатель без ответа»; Ornith, 17.10.26).
///   Рассуждению сигнала служит drafts-block его грамматики;
/// - явный frontmatter-флаг агента (`disable_reasoning`) или поднятый
///   ретрай-обёрткой `force_no_thinking` («думатель без ответа» дважды)
///   действуют на любом движке;
/// - облачные signal-агенты (native tools, без грамматики) не затрагиваются:
///   их поведение зафиксировано отдельными фиксами 09.10.26.
pub(crate) fn resolve_disable_reasoning(
    force_no_thinking: bool,
    has_agent_grammar: bool,
    agent_disable_reasoning: bool,
    uses_method_3_signal_contract: bool,
    engine_is_cloud: bool,
) -> bool {
    force_no_thinking
        || has_agent_grammar
        || agent_disable_reasoning
        || (uses_method_3_signal_contract && !engine_is_cloud)
}

/// Решение по принудительному обрыву reasoning-канала (ТЗ спеца 16.12.2026):
/// чистая функция (вход — только уже вычисленные флаги), чтобы поведение
/// было тестируемо без stub-движка (стенда RunContext в хосте нет).
///
/// Обрыв детектит ПЛАГИН (`GenerationResult.reasoning_truncated`, SSOT);
/// хост по пунктуации/длине не угадывает. Попытку выбрасываем ТОЛЬКО когда
/// нет выполненного действия (`action_found`): валидный тул/сигнал значит,
/// что ход уже дал результат и отбрасывать его нельзя. Счётчик попыток —
/// общий контур `thinking_no_answer` (лимит 3): исчерпан → честная ошибка
/// `AGENT_ERROR_PREFIX`; ниже лимита → ретрай с `force_no_thinking`
/// (`disable_reasoning=true` на уровне запроса), обрубок никуда не кладётся.
pub(crate) enum ReasoningTruncatedVerdict {
    /// Обрыва нет или действие уже выполнено — попытку не трогаем.
    Accept,
    /// Обрыв без действия, лимит ещё не исчерпан: отбросить попытку целиком
    /// (ни thought, ни llm_messages), следующая — без размышлений.
    RetryWithoutThinking,
    /// Обрыв без действия и счётчик исчерпан (уже ≥ лимита после инкремента):
    /// честная `AGENT_ERROR_PREFIX`-ошибка существующим путём (§0.7).
    HonestError,
}

pub(crate) fn reasoning_truncated_verdict(
    action_found: bool,
    reasoning_truncated: bool,
    thinking_no_answer_after_increment: usize,
    limit: usize,
) -> ReasoningTruncatedVerdict {
    if !reasoning_truncated || action_found {
        return ReasoningTruncatedVerdict::Accept;
    }
    if thinking_no_answer_after_increment >= limit {
        ReasoningTruncatedVerdict::HonestError
    } else {
        ReasoningTruncatedVerdict::RetryWithoutThinking
    }
}

/// SSOT: значение `tool_choice` для wire-запроса LLM.
///
/// Инвариант формы (инцидент 20.10.2026): `tool_choice` осмыслен ТОЛЬКО при
/// фактически приложенных wire-тулах (`tools[]`). Тулы на wire есть только у
/// нативных агентов (coder/research) — им достаточно `"auto"` (жёсткое
/// `"required"` баговано на Qwen3, #27767/#27217 — «падает/молчит»).
/// Прочим (legacy/сигнальные агенты) тулы на wire не идут вовсе: раньше им
/// отправлялся `"required"` — локальный движок поле молча игнорировал, а облако
/// форвардит буквально и получает невалидный запрос (пустой стрим ×3 у
/// validator). Значение «enforce» контролируется app-level GUARD'ом
/// `final_without_tools_verdict`, а не полем wire-запроса.
pub(crate) fn resolve_enforce_tool_choice(has_native_tools: bool) -> Option<&'static str> {
    if has_native_tools {
        Some("auto")
    } else {
        None
    }
}

/// Решение 1b (спец 18.12.2026): обрыв ВНУТРИ думателя у signal-агента на
/// движке с грамматикой НЕ докачивается. Докачка продлевает петлю черновиков
/// (сессия 1797580660263: 7 блоков «Готово!» на 7186 символов), структурный
/// выход — Phase 2 (JSON-only грамматика, think невозможен). Без грамматики
/// Phase 2 отключена, поэтому докачка остаётся единственным способом
/// завершить ответ — поведение прежнее.
///
/// Чистая функция: стенда RunContext в хосте нет (движок с грамматикой —
/// живой llama-server), поэтому решение тестируется отдельно от цикла.
pub(crate) fn signal_think_truncation_decision(
    has_signal_contract: bool,
    engine_supports_grammar: bool,
    combined: &str,
) -> bool {
    has_signal_contract && engine_supports_grammar && is_thinking_truncated(combined)
}

/// Честный ответ 1b на случай, если Phase 2 не спасёт сигнал: без него
/// `finish_agent_run` вернул бы пустой `Ok("")` вместо ошибки. При успешной
/// Phase 2 ответ перезаписывается содержимым сигнала.
pub(crate) fn signal_think_truncation_error(agent_id: &str) -> String {
    format!(
        "{} Агент '{}' оборван внутри размышления — сигнал не доставлен, нужен JSON-only повтор (Phase 2).",
        AGENT_ERROR_PREFIX, agent_id
    )
}

/// Пушить ли think-тела провальной попытки в чат после цикла.
///
/// Phase 2 спасла сигнал — тела и есть та петля мыслей, из-за которой Phase 2
/// запускалась (обрыв внутри думателя): в чат они не идут. Если тела уже
/// запушены в цикле (`bodies_pushed`) — повторно не пушим.
pub(crate) fn should_push_think_bodies(
    bodies_pushed: bool,
    signal_saved_before_phase2: bool,
    signal_saved: bool,
) -> bool {
    let phase2_rescued = !signal_saved_before_phase2 && signal_saved;
    !bodies_pushed && !phase2_rescued
}

impl<'a, L, S, C> RunContext<'a, L, S, C>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    /// Перехват принудительного обрыва reasoning по бюджету (ТЗ спеца
    /// 16.12.2026): ДО push_thinking_message и ДО принятия response.
    /// Сервер закрыл канал размышлений на бюджете посреди черновика —
    /// `response` может нести вторую половину черновика (сессия
    /// 1797388289525: начало ответа в thought, хвост + *Self-correction*
    /// юзеру). Если действие уже выполнено (тул/сигнал/валидный ход) —
    /// попытку НЕ отбрасываем. Иначе: общий контур попыток с
    /// thinking_no_answer (лимит 3), обрубок ни в thought, ни в
    /// llm_messages не кладём, ретрай сразу с force_no_thinking.
    ///
    /// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
    pub(crate) fn handle_reasoning_truncated(
        &mut self,
        gen: &GenerationResult,
        last_think_bodies: &mut Vec<String>,
        force_no_thinking: &std::cell::Cell<bool>,
    ) -> Option<DispatchCtl> {
        if gen.reasoning_truncated && !self.action_found {
            self.thinking_no_answer += 1;
            match reasoning_truncated_verdict(
                false,
                true,
                self.thinking_no_answer,
                3,
            ) {
                ReasoningTruncatedVerdict::HonestError => {
                    // Буфер тел последней (обрезанной) попытки — вон: пост-
                    // цикловый допош (signal-путь) иначе отправил бы обрубок
                    // в thought вопреки контракту перехвата.
                    last_think_bodies.clear();
                    self.final_response = format!("{} Агент '{}' 3 раза подряд получил принудительный обрыв канала размышлений по бюджету движка ({} токенов) без выполненного действия. Невозможно продолжить.", AGENT_ERROR_PREFIX, self.agent.id, self.engine.reasoning_budget());
                    return Some(DispatchCtl::Break);
                }
                ReasoningTruncatedVerdict::RetryWithoutThinking => {
                    (self.log_cb)(format!(
                        "⚠️ {}: канал размышлений упёрся в потолок {} токенов и был принудительно оборван — отбрасываем обрезанный ответ и повторяем без размышлений ({}/3)",
                        self.agent.id,
                        self.engine.reasoning_budget(),
                        self.thinking_no_answer
                    ));
                    force_no_thinking.set(true);
                    self.continuation_raw.clear();
                    self.continuation_mark = None;
                    // Тела отвергнутой попытки не должны долупшиться после
                    // цикла (signal-путь) — чистим буфер последней попытки.
                    last_think_bodies.clear();
                    return Some(DispatchCtl::Continue);
                }
                ReasoningTruncatedVerdict::Accept => unreachable!(
                    "verdict с (false, true, <3) не может быть Accept"
                ),
            }
        }
        None
    }
}
