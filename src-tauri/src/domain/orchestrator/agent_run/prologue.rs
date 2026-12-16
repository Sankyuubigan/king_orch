//! Пролог прогона агента: входные данные (вложения, signal-контракт) и
//! подготовка к циклу (тулы, native tools, грамматика, системный промпт,
//! история LLM, компакция).
//!
//! Перенесено из `run_agent_node` (декомпозиция 17.12.2026), поведение не менялось.

use super::super::*;
use super::*;

/// Входные данные прогона, резолвящиеся ДО события старта агента.
pub(crate) struct AgentInputs {
    pub attachments: Vec<ChatAttachment>,
    pub signal_contract: Option<SignalContract>,
    pub uses_method_3: bool,
}

/// Вложения (только vision-агентам) и signal-контракт агента.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
pub(crate) fn prepare_agent_inputs<L: Fn(String)>(
    agent: &AgentProfile,
    request_media: &RequestMedia,
    grammars_dir: &Path,
    log_cb: &L,
) -> AgentInputs {
    let attachments = setup::resolve_agent_attachments(agent, request_media, log_cb);

    // ── Определяем signal_contract РАНЬШЕ — нужен для корректного промпта (Method 3). ──
    let signal_contract = setup::resolve_signal_contract(agent, grammars_dir);
    let uses_method_3 = signal_contract.is_some();
    AgentInputs {
        attachments,
        signal_contract,
        uses_method_3,
    }
}

/// Всё, что готовится к циклу и переезжает в `RunContext`/цикл.
pub(crate) struct AgentRunPrep {
    pub attachments: Vec<ChatAttachment>,
    pub signal_contract: Option<SignalContract>,
    pub all_tools: Vec<(String, String, serde_json::Value)>,
    pub has_tools_for_prompt: bool,
    pub native_tools: Option<Vec<ToolDefinition>>,
    pub has_native_tools: bool,
    pub agent_grammar: Option<String>,
    pub hybrid_gbnf: Option<String>,
    pub llm_messages: Vec<LlmMessage>,
    pub invocation_dump: String,
    pub start_time: Instant,
    pub mem_mode: &'static str,
    pub active_grammar: Option<GrammarSpec>,
    pub has_agent_grammar: bool,
}

/// Подготовка к циклу: тулы, native tools, грамматика, промпт, история,
/// компакция, invocation-дамп и режим памяти.
///
/// Перенесено из run_agent_node (декомпозиция 17.12.2026), поведение не менялось.
#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_agent_run<L: Fn(String)>(
    engine: &LlmEngine,
    agent: &AgentProfile,
    messages: &[ChatMessage],
    user_text: &str,
    request_media: &RequestMedia,
    grammars_dir: &Path,
    max_gen_tokens: usize,
    model_params: &ModelParams,
    format_type: &str,
    cancel_flag: &Arc<AtomicBool>,
    injected_reports: &str,
    agent_frame: Option<&crate::domain::workflow_engine::agent_frame::AgentFrame>,
    caller_name: Option<&str>,
    stream_meta: &Arc<Mutex<StreamMeta>>,
    inputs: AgentInputs,
    log_cb: &L,
) -> AgentRunPrep {
    let AgentInputs {
        attachments,
        signal_contract,
        uses_method_3,
    } = inputs;

    let (all_tools, has_real_tools) = setup::assemble_all_tools(agent, log_cb);

    let has_tools_for_prompt = has_real_tools;

    // Шаг 7 (план 01.11.26): флаг «этот агент может emit'ить тул-конверт» —
    // часть стрим-стейта. Фронт по нему режет видимый текст на первой
    // ```json-оградке, не рисуя служебный конверт юзеру.
    if let Ok(mut m) = stream_meta.lock() {
        m.expect_tool_call = has_tools_for_prompt;
    }

    let native_tools = setup::build_native_tools(agent, &all_tools, has_real_tools, log_cb);
    // Кэш ДО перемещения native_tools в ctx: нужен в closures цикла (enforce_tool_choice).
    let has_native_tools = native_tools.is_some();

    let folder = agent.folder.as_deref().unwrap_or("");
    let is_native = folder == "coder" || folder == "research";
    let (agent_grammar, is_hybrid, hybrid_gbnf) =
        setup::load_agent_grammar_parts(agent, grammars_dir, signal_contract.as_ref(), is_native);

    let is_cloud = engine.is_cloud();
    let system_prompt = prompt_build::build_agent_system_prompt(
        agent,
        messages,
        has_tools_for_prompt,
        &all_tools,
        max_gen_tokens,
        signal_contract.as_ref(),
        is_native,
        is_hybrid,
        is_cloud,
        request_media,
        injected_reports,
    );

    let mut llm_messages = prompt_build::build_llm_messages(
        agent,
        &system_prompt,
        agent_frame,
        messages,
        user_text,
        request_media,
        log_cb,
    );

    prompt_build::compact_agent_context(
        engine,
        format_type,
        model_params,
        cancel_flag,
        log_cb,
        &mut llm_messages,
        max_gen_tokens,
        agent,
    );

    // Invocation-дамп для subcall: только то, что различается между вызовами
    // (task + отчёты коллег). Полный системный промпт агента живёт в .md файле
    // (SSOT) — его копия в сессии раздувала бы JSON на 5-11KB за каждый вызов.
    let invocation_dump = build_invocation_dump(user_text, injected_reports);

    let start_time = Instant::now();
    // Метка режима для лога пиков памяти: llm_worker графа зовёт run_agent_node
    // с caller_name == "workflow_engine", всё остальное — legacy (.md) режим.
    let mem_mode = if caller_name == Some("workflow_engine") {
        "graph"
    } else {
        "legacy"
    };

    let signal_think_budget = setup::compute_signal_think_budget(
        agent,
        signal_contract.as_ref(),
        max_gen_tokens,
        engine,
    );
    setup::apply_grammar_to_engine(
        engine,
        agent,
        agent_grammar.as_ref(),
        is_hybrid,
        signal_contract.as_ref(),
        signal_think_budget,
        grammars_dir,
        log_cb,
    );
    let active_grammar = setup::compute_active_grammar(
        is_hybrid,
        agent_grammar.as_ref(),
        signal_contract.as_ref(),
        signal_think_budget,
    );

    // Per-agent GBNF агенты (без signal_contract) выключают внешний think
    // (старое правило e1695e7). Облачные движки не применяют грамматику —
    // сигнал у них держится на промпте + native tools, см. has_agent_grammar
    // ниже по функции.
    let has_agent_grammar = agent_grammar.is_some() && !uses_method_3;

    AgentRunPrep {
        attachments,
        signal_contract,
        all_tools,
        has_tools_for_prompt,
        native_tools,
        has_native_tools,
        agent_grammar,
        hybrid_gbnf,
        llm_messages,
        invocation_dump,
        start_time,
        mem_mode,
        active_grammar,
        has_agent_grammar,
    }
}
