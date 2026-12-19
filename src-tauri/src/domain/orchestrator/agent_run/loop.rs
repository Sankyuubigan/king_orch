//! Скелет прогона агента: пролог (setup/prompt_build) → цикл итераций
//! (шаги — методы `RunContext` в соседних файлах) → завершение (finish).
//!
//! Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;
use super::*;

use super::step_macros::{step, step_opt, step_res_opt};

/// Прогон одного агента: цикл LLM-вызовов с тулами/сигналами/докачками.
///
/// Перенесено из `orchestrator/mod.rs` (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_agent_node<L, S, C>(
    log_cb: L,
    status_cb: S,
    subcall_cb: C,
    engine: &LlmEngine,
    agent: &AgentProfile,
    agents: &[AgentProfile],
    user_text: String,
    _history: Vec<ChatMessage>,
    request_media: Arc<RequestMedia>,
    image_artifacts: Arc<ImageArtifactRegistry>,
    max_gen_tokens: usize,
    model_params: &ModelParams,
    format_type: &str,
    cancel_flag: Arc<AtomicBool>,
    depth: usize,
    all_sub_calls: &mut Vec<SubCall>,
    caller_name: Option<String>,
    bins_dir: &Path,
    grammars_dir: &Path,
    messages: &mut Vec<ChatMessage>,
    msg_counter: &mut u32,
    injected_reports: String,
    // Фрейм ноды (NodeDef.system_prompt_file, шаг графа): доп. сообщение сразу
    // после system-промпта агента, ПЕРЕД историей (см. workflow_engine::agent_frame).
    // None — нода/вызов без фрейма; None не меняет существующее поведение.
    agent_frame: Option<crate::domain::workflow_engine::agent_frame::AgentFrame>,
    stream_meta: Arc<Mutex<StreamMeta>>,
    allow_stream: bool,
    prompt_log: Option<std::path::PathBuf>,
    session_id: String,
    workspace_root: std::path::PathBuf,
    // Авто-зона записи пайплайна (обычно == workspace_root; для «Аналитика кода» —
    // <workspace_root>/.agents_workspace).
    write_root: std::path::PathBuf,
    // Поведение при записи вне write_root (Prompt | Deny).
    write_outside: crate::infra::WriteOutside,
    out_pending_signal: &mut Option<ChatMessage>,
) -> Result<String, String>
where
    L: Fn(String) + Clone + Send + Sync + 'static,
    S: Fn(String, u8) + Clone + Send + Sync + 'static,
    C: Fn(&SubCall) + Clone + Send + Sync + 'static,
{
    if depth > 5 {
        return Err("Превышена максимальная глубина вложенности сабагентов".into());
    }
    log_cb(format!(
        "▶ Запуск агента: {} (глубина: {})",
        agent.name, depth
    ));

    // Если вызов пришёл не из workflow_engine (напр. legacy .md чат или сабагент),
    // применяем кастомную температуру агента из frontmatter поверх переданных model_params.
    // Из workflow_engine параметры уже приходят с учётом полного каскада приоритетов.
    let params_override = setup::agent_params_override(agent, model_params, caller_name.as_deref());
    let model_params: &ModelParams = params_override.as_ref().unwrap_or(model_params);

    let inputs = prologue::prepare_agent_inputs(agent, &request_media, grammars_dir, &log_cb);
    let uses_method_3 = inputs.uses_method_3;
    if uses_method_3 {
        log_cb(format!(
            "📋 Агент '{}': обнаружен signal-контракт (Method 3) — промпт будет адаптирован",
            agent.id
        ));
    }

    // 4.2: публикуем событие старта в in-process шину (статус агента для UI/логов).
    crate::infra::event_bus::global_bus().publish(crate::infra::event_bus::AgentEvent::Spawned {
        agent: agent.id.clone(),
        namespace: caller_name.as_deref().unwrap_or("main").to_string(),
    });

    // ── Маркер стрима: куда выводить токены этого агента ──
    let _stream_guard = setup::begin_agent_stream(&stream_meta, agent, allow_stream);

    // ── Вариант А (ТЗ спеца 19.12.2026, шаг 1): bounded-контракт (слотовый план
    // вердиктов — валидатор) поднимает бюджет генерации агента до
    // `резерв конверта + reasoning_budget`. Глобальный config.max_gen_tokens не
    // меняется; неслотовые контракты и reasoning_budget == 0 не затронуты.
    // Эффективный бюджет обязан дойти до грамматики (потолок думы), генерации
    // (n_predict), компакции и докачек — поэтому тень здесь, до prepare_agent_run.
    let effective_max_gen =
        setup::effective_signal_max_gen(max_gen_tokens, inputs.signal_contract.as_ref(), engine);
    if effective_max_gen != max_gen_tokens {
        let reserve = inputs
            .signal_contract
            .as_ref()
            .map(|c| contract_envelope_tokens(&c.value_schema))
            .unwrap_or(0);
        log_cb(format!(
            "⚖️ Агент '{}': bounded-контракт — max_gen {} → {} (резерв конверта {} + reasoning_budget {})",
            agent.id,
            max_gen_tokens,
            effective_max_gen,
            reserve,
            engine.reasoning_budget()
        ));
    }
    let max_gen_tokens = effective_max_gen;

    let prep = prologue::prepare_agent_run(
        engine,
        agent,
        messages,
        &user_text,
        &request_media,
        grammars_dir,
        max_gen_tokens,
        model_params,
        format_type,
        &cancel_flag,
        &injected_reports,
        agent_frame.as_ref(),
        caller_name.as_deref(),
        &stream_meta,
        inputs,
        &log_cb,
    );
    let prologue::AgentRunPrep {
        attachments,
        signal_contract,
        all_tools,
        has_tools_for_prompt,
        native_tools,
        has_native_tools,
        hybrid_gbnf,
        llm_messages,
        invocation_dump,
        start_time,
        mem_mode,
        active_grammar,
        has_agent_grammar,
        ..
    } = prep;

    // ── Контекст цикла (dispatch.rs): всё разделяемое мутабельное состояние
    // упаковано в RunContext; блоки инструментов и сабагентов вынесены в методы
    // execute_tool_call / handle_subagent_call. Иммутабельные ссылки/Arc продублированы
    // локально для читаемости тела цикла (Clone/Copy, без рассинхронизации).
    let mut ctx = RunContext {
        engine,
        agent,
        agents,
        model_params,
        format_type,
        cancel_flag: cancel_flag.clone(),
        stream_meta: stream_meta.clone(),
        prompt_log: prompt_log.clone(),
        depth,
        has_tools_for_prompt,
        all_tools,
        log_cb: log_cb.clone(),
        status_cb: status_cb.clone(),
        subcall_cb: subcall_cb.clone(),
        bins_dir,
        grammars_dir,
        session_id: session_id.clone(),
        request_media,
        image_artifacts,
        workspace_root: workspace_root.clone(),
        write_root: write_root.clone(),
        write_outside,
        approver: crate::infra::global_approver(),
        llm_messages,
        messages,
        msg_counter,
        all_sub_calls,
        final_response: String::new(),
        phase1_thinking: None,
        tool_calls: Vec::new(),
        consecutive_failed_tools: 0,
        spill_idx: 0,
        consecutive_incomplete: 0,
        thinking_no_answer: 0,
        consecutive_invalid_targets: 0,
        last_thinking_len: 0,
        stalled_continuations: 0,
        signal_saved: false,
        signal_analysis: String::new(),
        pending_signal: None,
        signal_contract: signal_contract.clone(),
        continuation_count: 0,
        continuation_restarts: 0,
        restart_regens: 0,
        continuation_raw: String::new(),
        continuation_mark: None,
        continuation_is_answer: false,
        action_found: false,
        thought_logged: false,
        active_grammar,
        native_tools,
        native_used: false,
        prompt_tool_used: false,
        native_final_retries: 0,
        signal_final_retries: 0,
        hybrid_gbnf,
    };

    // force_no_thinking — Cell ВНЕ цикла итераций: поднятый ретрай-обёрткой
    // («думатель без ответа») флаг обязан действовать и на следующей попытке.
    // Раньше Cell объявлялась внутри тела цикла и пересоздавалась на каждой
    // итерации: «ПРИНУДИТЕЛЬНО отключаем думатель» логировался, а следующий
    // вызов снова шёл с thinking (доказано логом 17.10.26 18:03).
    let force_no_thinking = std::cell::Cell::new(false);
    // Тела think-блоков последней попытки + флаг «уже запушены в цикле».
    // Сигнальный путь завершает попытку через DispatchCtl::Break
    // (handle_emit_signal / execute_native_tool_calls), поэтому thought-блок
    // внутри цикла для сигнальных агентов не выполняется — пуш тел делаем
    // после цикла (перед SubCall), иначе тела слотов валидатора теряются
    // из messages[] и SubCall.thinking (пустой reasoning_full в отчётах).
    let mut last_think_bodies: Vec<String> = Vec::new();
    let mut bodies_pushed = false;

    for iter in 1..=30 {
        if cancel_flag.load(Ordering::SeqCst) {
            return Err("Прервано пользователем".to_string());
        }

        // Шаг 7 (план 01.11.26, D2): перед КАЖДЫМ новым LLM-вызовом при
        // активном чат-стриме сбрасываем стрим-пузырь. Между итерациями
        // (вызов тула → новый вызов LLM) автор стрима не меняется, и фронт
        // структурно не может отличить новую итерацию от продолжения — буфер
        // копил текст всех вызовов подряд. Событие принимает chat.rs
        // (log_cb-маркер → stream_reset) и фронт (onStreamReset).
        if stream_meta.lock().map(|m| m.kind == "message").unwrap_or(false) {
            log_cb("🧹 Сброс стрима: новая итерация агента".to_string());
        }

        // Восстанавливаем активную грамматику перед каждым generate_chat().
        // take_pending_grammar() consume-and-clear сбрасывает грамматику после
        // каждого вызова; единая точка восстановления вместо ручных вызовов
        // в каждой ветке continue (устраняет баги пропуска restore).
        // force_no_thinking переключает signal-агента на JSON-only конверт:
        // гибрид с think-блоком в этом состоянии разрешал бы петлю мыслей.
        ctx.restore_grammar(force_no_thinking.get());
        // Нативные инструменты (OpenAI tools[]) — тоже consume-and-clear
        // (take_pending_tools); восстанавливаются на КАЖДОЙ итерации native-агентов.
        ctx.restore_tools();

        // Тела think-блоков считаются на каждой попытке (ниже) и переживают
        // выход из цикла через внешние last_think_bodies / bodies_pushed.

        ctx.trim_context_to_ceiling(max_gen_tokens);

        // ── Снимок точного входа модели (правило «модель видит только записанное») ──
        if let Some(ref pl) = prompt_log {
            let logged_tokens = engine
                .get_tokens_count(&ctx.llm_messages, format_type)
                .unwrap_or(0);
            write_prompt_log(pl, &agent.name, iter, logged_tokens, &ctx.llm_messages);
        }

        let gen_start = Instant::now();
        // Для облака max_gen_tokens — локальный резерв, на wire не уходящий
        // (инвариант llm_backend.rs): в логе он обязан выглядеть как «нет лимита»,
        // иначе при разборе инцидентов читатель ищет несуществующий кап.
        let max_gen_label = if engine.is_cloud() {
            "∞ (облако, без лимита)".to_string()
        } else {
            max_gen_tokens.to_string()
        };
        log_cb(format!(
            ">>> [{}] LLM вызов #{}, msgs={}, max_gen={}, глубина={}",
            agent.name,
            iter,
            ctx.llm_messages.len(),
            max_gen_label,
            depth
        ));
        let ctx_label = format!("{}:{}#{}", mem_mode, agent.name, iter);
        // Обёртка генерации с детектом переполнения контекста и повтором (item 4).
        // Расчёт disable_reasoning — в resolve_disable_reasoning() ниже: signal-контракт
        // на локальном движке теперь принудительно без внешнего think (причина —
        // «думатель без ответа» на Ornith, 17.10.26). force_no_thinking и
        // has_agent_grammar объявлены вне цикла (см. выше по функции).
        // tool_choice — ТОЛЬКО из SSOT: следование wire-инварианту «нет тулов —
        // нет tool_choice» (инцидент 20.10.2026, пустой стрим ×3 у validator).
        let gen = ctx.generate_with_retries(
            iter,
            max_gen_tokens,
            &attachments,
            force_no_thinking.get(),
            has_agent_grammar,
            uses_method_3,
            has_native_tools,
            &ctx_label,
        )?;
        let raw_response = gen.text.clone();
        let reasoning = gen.reasoning.clone();
        let stop_reason = gen.stop_reason.clone();

        log_cb(format!(
            "<<< [{}] LLM за {:.1}с, ответ {} символов",
            agent.name,
            gen_start.elapsed().as_secs_f32(),
            raw_response.chars().count()
        ));

        // ── Режим продолжения: парсим весь накопленный текст, а не последний кусок
        // (JSON/ответ может быть разорван между итерациями докачки) ──
        // Вычисляется ДО native/dispatch-веток: извлечение think-тел ниже должно
        // покрыть ЛЮБОЙ выход из итерации, включая их DispatchCtl::Break.
        let (is_continuation, combined) = ctx.continuation_state(&raw_response);
        last_think_bodies = if is_continuation {
            extract_think_content(&combined)
        } else {
            extract_think_content(&raw_response)
        };

        // ── Детект рестарта при докачке (granite/Spark/LFM-класс, прогоны 04.11.26) ──
        step_opt!(ctx.handle_continuation_restart(&raw_response, &force_no_thinking));

        // ── Нативный OpenAI tools[]: модель вернула ПРЯМЫЕ tool_calls (без
        // legacy-JSON-конверта). Исполняем все вызовы за один ход (execute_native_tool_calls,
        // OpenAI-формат истории: assistant c tool_calls + role "tool") и переходим к
        // следующей итерации цикла. GUARD «финал без тулов» сработает ТОЛЬКО на
        // текстовых финалах (см. ниже) — ретраит, пока количество попыток < 2.
        if !gen.tool_calls.is_empty() {
            log_cb(format!(
                "🧩 [{}] Native tools[]: {} вызов(ов), стоп: {}",
                agent.name,
                gen.tool_calls.len(),
                stop_reason
            ));
            step!(ctx.execute_native_tool_calls(
                &gen.tool_calls,
                gen_start,
                &clean_thought_tags(&raw_response),
            ));
        }

        // mut: ветка финализации докачки ответа (ниже) подменяет пустой кусок
        // извлечённым из combined ответом — дальше идёт штатный путь финала.
        let mut response = clean_thought_tags(&raw_response);
        ctx.action_found = false;
        ctx.thought_logged = false;

        let parse_target = if is_continuation {
            clean_thought_tags(&combined)
        } else {
            response.clone()
        };

        // Пустой ответ: финализация answer-докачки / докачка размышлений /
        // думатель без ответа / пустые попытки.
        step_res_opt!(ctx.handle_empty_response(
            &mut response,
            &combined,
            &raw_response,
            &reasoning,
            &stop_reason,
            is_continuation,
            &force_no_thinking,
            &ctx_label,
        ));

        // Обрыв видимого ответа по MAX_TOKENS — докачка с места обрыва.
        step_res_opt!(ctx.handle_cutoff_continuation(
            &stop_reason,
            &parse_target,
            &raw_response,
            &force_no_thinking,
            &ctx_label,
        ));

        // Tool-call: валидный вызов / распознанный конверт с битыми arguments.
        step_res_opt!(ctx.handle_tool_call_parse(
            &parse_target,
            &raw_response,
            &combined,
            &response,
            is_continuation,
            gen_start,
        ));

        // Слотовые вердикты сигнала (Вариант B) + диагностика провала сборки.
        step_res_opt!(ctx.handle_slot_signal(
            &parse_target,
            &raw_response,
            &combined,
            &response,
            is_continuation,
            gen_start,
        ));

        // Легаси-маршрутизация {target: ...} — только без signal-контракта.
        step_res_opt!(ctx.handle_legacy_routing(
            &parse_target,
            &raw_response,
            &combined,
            &response,
            is_continuation,
            gen_start,
            max_gen_tokens,
        ));

        // ── Перехват принудительного обрыва reasoning по бюджету (ТЗ спеца
        // 16.12.2026): ДО push_thinking_message и ДО принятия response.
        // Сервер закрыл канал размышлений на бюджете посреди черновика —
        // `response` может нести вторую половину черновика (сессия
        // 1797388289525: начало ответа в thought, хвост + *Self-correction*
        // юзеру). Если действие уже выполнено (тул/сигнал/валидный ход) —
        // попытку НЕ отбрасываем. Иначе: общий контур попыток с
        // thinking_no_answer (лимит 3), обрубок ни в thought, ни в
        // llm_messages не кладём, ретрай сразу с force_no_thinking.
        // Заодно закрываем утечку мыслей отвергнутой thinking_no_answer-
        // попытки: её пуш ниже (`!response.is_empty()`-блок) теперь стоит
        // ПОСЛЕ этого перехвата и после блокировки пустого response
        // (см. thinking_no_answer ниже — там пуш подавлен тем же условием).
        step_opt!(ctx.handle_reasoning_truncated(
            &gen,
            &mut last_think_bodies,
            &force_no_thinking,
        ));

        ctx.push_thoughts_for_attempt(
            &mut bodies_pushed,
            &last_think_bodies,
            &reasoning,
            &raw_response,
            &combined,
            is_continuation,
            &response,
            gen_start,
        );

        // thinking_no_answer: пустой ответ при непустом reasoning-канале.
        // МЫСЛИ отвергнутой попытки сюда не попадают: пуш выше работает
        // только при `!response.is_empty()` (а здесь response пуст по
        // условию) — порядок блоков утечку уже исключает; явный сброс
        // буфера ниже дополнительно страхует пост-цикловый допош.
        step_opt!(ctx.handle_thinking_no_answer(
            &response,
            &reasoning,
            &raw_response,
            &combined,
            &stop_reason,
            is_continuation,
            &mut last_think_bodies,
            &force_no_thinking,
        ));

        // Незавершённое действие: JSON-размышление без target/tool.
        step_opt!(ctx.handle_incomplete_action(
            &parse_target,
            &raw_response,
            &combined,
            is_continuation,
        ));

        // ── Артефакт докачки: ответ начался с многоточия — модель продолжила
        // оборванный думатель вместо самостоятельного ответа, начало потеряно.
        // НЕ финализируем и НЕ перегенерируем всё с нуля: хвост уже в истории
        // (assistant), просим написать ответ С НАЧАЛА — результат не теряется.
        // Проверяем именно то, что станет финальным ответом (после вырезки
        // думателя), т.к. сырой текст может начинаться с маркеров размышлений.
        step_opt!(ctx.handle_ellipsis_restart(&combined, &response, &raw_response));

        // Финальный текстовый ответ: фолбэк-сигнал, GUARD «финал без действия»,
        // сборка final_response (при докачке — из combined).
        step_opt!(ctx.finalize_text_answer(
            &response,
            &raw_response,
            &combined,
            is_continuation,
        ));
    }

    // Пост-цикловая часть: hybrid-вердикт, Phase 2 fallback, детерминированный
    // fallback сигнала, допуш think-тел, SubCall, событие шины и плагины.
    let final_response = ctx.finish_agent_run(
        mem_mode,
        max_gen_tokens,
        &invocation_dump,
        start_time,
        caller_name.as_deref(),
        &last_think_bodies,
        bodies_pushed,
        out_pending_signal,
    );
    Ok(final_response)
}
